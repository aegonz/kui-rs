//! The text view keeps the primary mouse-down of the press held now, for a
//! window drag to hand to AppKit (`window::title_bar`), and lets it go when
//! that press ends.
//!
//! AppKit's views are main-thread objects, so this test runs without the
//! test harness (`harness = false`): `main` is the process's main thread.
//! The view is installed over a view in no window
//! (`TextView::install_headless`), and the presses are AppKit's mouse
//! events made from `CGEvent`s, as the window server's are, sent to it as
//! AppKit would. It checks:
//! - a primary press is kept, the same event, and a take hands it over
//!   once;
//! - a newer press replaces it;
//! - its button-up, a loss of key, and the shut each drop it;
//! - a secondary press is never kept, and leaves the primary's in place.

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("test result: ok. 0 passed; 0 failed; 0 ignored (macOS only)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::sync::LazyLock;

    use kui_host::app::ime_slot::ime_slot;
    use kui_host::app::menu::CommandWords;
    use kui_host::app::menu_titles::MenuTitles;
    use kui_host::input::{KeyNotes, KeyTime, TextFrom, TextInputEvent};
    use kui_host::window::text_view::{TextHost, TextView};
    use kui_types::{Command, ImeSnapshot, TextEntry};
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::{MainThreadMarker, MainThreadOnly, msg_send};
    use objc2_app_kit_03::{NSEvent, NSEventType, NSView};
    use objc2_core_graphics_03::{CGEvent, CGEventType, CGMouseButton};
    use objc2_foundation_03::NSPoint as CGPoint;

    static WORDS: CommandWords = CommandWords::new();
    static TITLES: LazyLock<MenuTitles> = LazyLock::new(MenuTitles::new);

    /// The app's side, which no press reaches.
    struct Host;

    impl TextHost for Host {
        fn make_calls(&self) -> u32 {
            0
        }

        fn send(&self, _input: TextInputEvent, _from: TextFrom) -> TextEntry {
            TextEntry::fresh(1)
        }

        fn command(
            &self,
            _command: Command,
            _text: String,
            _seen: u32,
            _repeat: bool,
            _key: Option<KeyTime>,
        ) {
        }

        fn read_clipboard(&self) -> Option<String> {
            None
        }

        fn menu_took(&self, _at: KeyTime) {}

        fn commands(&self) -> &CommandWords {
            &WORDS
        }

        fn titles(&self) -> &MenuTitles {
            &TITLES
        }
    }

    /// AppKit's mouse event of `kind` at (`x`, 10) on the screen, made from
    /// a `CGEvent` as the window server's are.
    fn press(kind: CGEventType, x: f64) -> Retained<NSEvent> {
        let button = match kind {
            CGEventType::RightMouseDown | CGEventType::RightMouseUp => CGMouseButton::Right,
            _ => CGMouseButton::Left,
        };
        let event = CGEvent::new_mouse_event(None, kind, CGPoint::new(x, 10.0), button)
            .expect("a mouse event");
        NSEvent::eventWithCGEvent(&event).expect("AppKit's mouse event")
    }

    /// Send `event` to `view` as AppKit sends a mouse event to its view.
    fn send(view: &TextView, event: &NSEvent) {
        // SAFETY: the view's own responder methods, which take one event
        // and return nothing.
        let () = unsafe {
            match event.r#type() {
                NSEventType::LeftMouseDown => msg_send![view, mouseDown: event],
                NSEventType::LeftMouseUp => msg_send![view, mouseUp: event],
                NSEventType::RightMouseDown => msg_send![view, rightMouseDown: event],
                NSEventType::RightMouseUp => msg_send![view, rightMouseUp: event],
                other => panic!("no mouse event of type {other:?} here"),
            }
        };
    }

    fn same(kept: Option<Retained<NSEvent>>, event: &NSEvent) -> bool {
        kept.is_some_and(|kept| std::ptr::eq(&raw const *kept, event))
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        // SAFETY: NSView's initializer on a fresh allocation.
        let root: Retained<NSView> = unsafe { msg_send![NSView::alloc(mtm), init] };
        let (slot, _tx) = ime_slot(ImeSnapshot::NONE);
        let view = TextView::install_headless(&root, KeyNotes::new(), Box::new(Host), slot)
            .expect("on the main thread");
        let mut passed = 0;
        let mut check = |name: &str, body: &dyn Fn()| {
            autoreleasepool(|_| body());
            assert!(view.take_kept_down().is_none(), "{name}: nothing left kept");
            println!("test {name} ... ok");
            passed += 1;
        };

        check("a_primary_press_is_kept_and_taken_once", &|| {
            let down = press(CGEventType::LeftMouseDown, 10.0);
            send(&view, &down);
            assert!(same(view.take_kept_down(), &down), "the press itself");
            assert!(view.take_kept_down().is_none(), "taken once");
        });

        check("a_newer_press_replaces_it", &|| {
            let first = press(CGEventType::LeftMouseDown, 10.0);
            let second = press(CGEventType::LeftMouseDown, 20.0);
            send(&view, &first);
            send(&view, &second);
            assert!(same(view.take_kept_down(), &second));
        });

        check("its_release_drops_it", &|| {
            send(&view, &press(CGEventType::LeftMouseDown, 10.0));
            send(&view, &press(CGEventType::LeftMouseUp, 10.0));
            assert!(view.take_kept_down().is_none());
        });

        check("a_loss_of_key_drops_it", &|| {
            send(&view, &press(CGEventType::LeftMouseDown, 10.0));
            view.focus_changed(false);
            assert!(view.take_kept_down().is_none());
        });

        check("a_secondary_press_is_never_kept", &|| {
            send(&view, &press(CGEventType::RightMouseDown, 10.0));
            assert!(view.take_kept_down().is_none());
            let down = press(CGEventType::LeftMouseDown, 10.0);
            send(&view, &down);
            send(&view, &press(CGEventType::RightMouseDown, 10.0));
            send(&view, &press(CGEventType::RightMouseUp, 10.0));
            assert!(same(view.take_kept_down(), &down), "the primary's stays");
        });

        // Last: the view takes no text after it.
        check("the_shut_drops_it", &|| {
            send(&view, &press(CGEventType::LeftMouseDown, 10.0));
            view.shut();
            assert!(view.take_kept_down().is_none());
        });

        println!("test result: ok. {passed} passed; 0 failed; 0 ignored");
    }
}
