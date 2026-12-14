//! The connected screens' facts, read from AppKit on the main thread
//! (`harness = false`: this `main` runs on it). Opens no window.
//!
//! Each screen's display number comes from its device description, a
//! dictionary read by a key and a class: a read that found nothing would
//! leave every screen without a number, a UUID and its EDID numbers, and
//! every saved placement matched by its display's name. One screen is the
//! main display, by that number. A machine with no display passes with
//! nothing checked, and says so.

#[cfg(target_os = "macos")]
fn main() {
    let screens = kui_host::window::placement::connected_screens();
    if screens.is_empty() {
        println!("screens: no display is connected, nothing checked");
        return;
    }
    for screen in &screens {
        assert_ne!(screen.id, 0, "a screen with no display number");
        assert!(screen.uuid.is_some(), "display {} has no UUID", screen.id);
        assert!(
            screen.visible.h <= screen.frame.h,
            "display {}'s visible frame is taller than the display",
            screen.id
        );
    }
    let main = screens.iter().filter(|screen| screen.main).count();
    assert_eq!(main, 1, "the main display is one of the screens");
    println!("screens: {} checked", screens.len());
}

#[cfg(not(target_os = "macos"))]
fn main() {}
