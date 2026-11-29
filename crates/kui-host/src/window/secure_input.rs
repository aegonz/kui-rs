//! macOS's secure event input, held while a password field has the key
//! focus: no other process can read the keys typed meanwhile, as with
//! AppKit's own secure text field.
//!
//! The system counts each process's `EnableSecureEventInput` calls and
//! needs one `DisableSecureEventInput` for each, and the keyboard stays
//! secure for the whole system while any count is held. [`SecureInput`]
//! holds at most one count and gives it back when it drops, so its owner
//! cannot leave one behind, whatever order the focus, the key window and
//! the close come in. A take that fails holds nothing, so it is not given
//! back either: the count it would give back may be another holder's.
//!
//! Carbon's two calls are not thread safe (`CarbonEventsCore.h`): a guard
//! is made on the main thread only ([`SecureInput::new`] takes its
//! marker), and it is neither `Send` nor `Sync`, so it is used and dropped
//! there.
#![allow(unsafe_code)]

use std::cell::Cell;
use std::marker::PhantomData;

use objc2_06::MainThreadMarker;

/// One count of secure event input, held or not. Main thread only: it is
/// neither `Send` nor `Sync`.
///
/// ```compile_fail
/// fn sent<T: Send>() {}
/// sent::<kui_host::window::secure_input::SecureInput>();
/// ```
///
/// ```compile_fail
/// fn shared<T: Sync>() {}
/// shared::<kui_host::window::secure_input::SecureInput>();
/// ```
///
/// The path both checks name is the type's:
///
/// ```
/// let _: Option<kui_host::window::secure_input::SecureInput> = None;
/// ```
pub struct SecureInput {
    held: Cell<bool>,
    /// Takes the count (`true`) or gives it back (`false`): Carbon's
    /// calls, or a test's recorder. A take answers whether it took one.
    calls: fn(bool) -> bool,
    /// Keeps it on the thread that made it: `Cell` alone is `Send`.
    _main: PhantomData<*const ()>,
}

impl std::fmt::Debug for SecureInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureInput")
            .field("held", &self.held.get())
            .finish_non_exhaustive()
    }
}

impl SecureInput {
    /// A guard holding nothing, on the main thread.
    pub const fn new(_mtm: MainThreadMarker) -> Self {
        Self::with_calls(carbon)
    }

    /// A guard that makes `calls` (`test`).
    pub(crate) const fn with_calls(calls: fn(bool) -> bool) -> Self {
        Self {
            held: Cell::new(false),
            calls,
            _main: PhantomData,
        }
    }

    /// Hold the count when `on`, else give it back: one call only when
    /// that changes. A take that fails leaves nothing held, and the next
    /// `hold(true)` tries again.
    pub fn hold(&self, on: bool) {
        if self.held.get() != on {
            self.held.set((self.calls)(on) && on);
        }
    }

    /// Whether the count is held.
    pub fn held(&self) -> bool {
        self.held.get()
    }
}

impl Drop for SecureInput {
    fn drop(&mut self) {
        self.hold(false);
    }
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn EnableSecureEventInput() -> i32;
    fn DisableSecureEventInput() -> i32;
}

/// Carbon's call for `on`, and whether it succeeded; a failure is logged.
fn carbon(on: bool) -> bool {
    // SAFETY: HIToolbox's functions, with no arguments. They are not
    // thread safe; the guard that calls them was made with the main
    // thread's marker and cannot leave that thread (module doc).
    let status = unsafe {
        if on {
            EnableSecureEventInput()
        } else {
            DisableSecureEventInput()
        }
    };
    if status != 0 {
        tracing::warn!(status, on, "secure event input call failed");
    }
    status == 0
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::SecureInput;

    thread_local! {
        static CALLS: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }

    fn record(on: bool) -> bool {
        CALLS.with_borrow_mut(|calls| calls.push(on));
        true
    }

    /// A take that fails.
    fn refuse(on: bool) -> bool {
        CALLS.with_borrow_mut(|calls| calls.push(on));
        !on
    }

    fn calls() -> Vec<bool> {
        CALLS.with_borrow_mut(std::mem::take)
    }

    /// However often the owner asks, the guard takes one count and gives
    /// back exactly that one, and gives it back when it drops.
    #[test]
    fn the_guard_holds_one_count_at_most() {
        let guard = SecureInput::with_calls(record);
        guard.hold(false);
        assert!(calls().is_empty(), "nothing held, nothing to give back");
        guard.hold(true);
        guard.hold(true);
        assert!(guard.held());
        assert_eq!(calls(), [true], "one count");
        guard.hold(false);
        guard.hold(false);
        assert_eq!(calls(), [false], "given back once");
        guard.hold(true);
        drop(guard);
        assert_eq!(calls(), [true, false], "a drop gives it back");
        drop(SecureInput::with_calls(record));
        assert!(
            calls().is_empty(),
            "a guard that held nothing gives nothing back"
        );
    }

    /// A take that fails holds nothing: the guard gives nothing back, not
    /// even when it drops (the count would be another holder's), and asks
    /// again at the next take.
    #[test]
    fn a_failed_take_holds_nothing() {
        let guard = SecureInput::with_calls(refuse);
        guard.hold(true);
        assert!(!guard.held(), "refused");
        guard.hold(false);
        guard.hold(true);
        drop(guard);
        assert_eq!(calls(), [true, true], "two takes, nothing given back");
    }

    /// Whatever its owner asks, in any order (here a password field
    /// focused and left, the window made key and resigned, the view
    /// closed), the guard's calls alternate and end given back. The text
    /// view's own rules are tested with the view
    /// (`text_view::tests::every_order_of_mode_key_and_shut_holds_secure_input_rightly`).
    #[test]
    fn every_order_of_focus_key_and_close_balances() {
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Password(bool),
            Key(bool),
            Close,
        }
        let steps = [
            Step::Password(true),
            Step::Password(false),
            Step::Key(true),
            Step::Key(false),
            Step::Close,
        ];
        // Every sequence of four steps, from every start.
        for start in [(false, false), (true, false), (false, true), (true, true)] {
            for n in 0..steps.len().pow(4) {
                let guard = SecureInput::with_calls(record);
                let (mut password, mut key) = start;
                let mut closed = false;
                guard.hold(password && key);
                let mut order = Vec::new();
                let mut rest = n;
                for _ in 0..4 {
                    let step = steps[rest % steps.len()];
                    rest /= steps.len();
                    order.push(step);
                    match step {
                        Step::Password(on) => password = on,
                        Step::Key(on) => key = on,
                        Step::Close => closed = true,
                    }
                    guard.hold(password && key && !closed);
                    assert_eq!(guard.held(), password && key && !closed, "{order:?}");
                }
                drop(guard);
                let made = calls();
                assert!(
                    made.iter().enumerate().all(|(i, &on)| on == (i % 2 == 0)),
                    "alternating from a take: {order:?} {made:?}"
                );
                assert_eq!(made.len() % 2, 0, "balanced: {order:?} {made:?}");
            }
        }
    }
}
