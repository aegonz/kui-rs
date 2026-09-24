//! Process-wide window focus snapshot helpers.

use std::sync::{Mutex, OnceLock};

use crate::interaction::FocusedElement;

use super::WindowSessionId;

/// The currently focused element across all windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalFocusedElement {
    /// Window session that owns the focused element.
    pub session_id: WindowSessionId,
    /// Element focus target within that window.
    pub target: FocusedElement,
}

#[derive(Debug, Default)]
struct WindowFocusState {
    current_window_session: Option<WindowSessionId>,
    focused_element: Option<GlobalFocusedElement>,
}

static WINDOW_FOCUS_STATE: OnceLock<Mutex<WindowFocusState>> = OnceLock::new();

fn focus_state() -> &'static Mutex<WindowFocusState> {
    WINDOW_FOCUS_STATE.get_or_init(|| Mutex::new(WindowFocusState::default()))
}

/// Return the OS-focused KUI window session, if any.
pub fn current_window_session() -> Option<WindowSessionId> {
    focus_state()
        .lock()
        .expect("window focus state mutex poisoned")
        .current_window_session
}

/// Return the focused element in the currently active window, if any.
pub fn focused_element_globally() -> Option<GlobalFocusedElement> {
    focus_state()
        .lock()
        .expect("window focus state mutex poisoned")
        .focused_element
        .clone()
}

pub(crate) fn set_current_window(session_id: Option<WindowSessionId>) {
    let mut state = focus_state()
        .lock()
        .expect("window focus state mutex poisoned");
    state.current_window_session = session_id;
    if session_id.is_none() {
        state.focused_element = None;
    }
}

pub(crate) fn set_focused_element(session_id: WindowSessionId, target: Option<FocusedElement>) {
    let mut state = focus_state()
        .lock()
        .expect("window focus state mutex poisoned");

    if state.current_window_session == Some(session_id) {
        state.focused_element = target.map(|target| GlobalFocusedElement { session_id, target });
    }
}

pub(crate) fn clear_window_focus_state(session_id: WindowSessionId) {
    let mut state = focus_state()
        .lock()
        .expect("window focus state mutex poisoned");

    if state.current_window_session == Some(session_id) {
        state.current_window_session = None;
    }
    if state
        .focused_element
        .as_ref()
        .is_some_and(|focused| focused.session_id == session_id)
    {
        state.focused_element = None;
    }
}

#[cfg(test)]
pub(crate) fn reset_focus_state_for_tests() {
    *focus_state()
        .lock()
        .expect("window focus state mutex poisoned") = WindowFocusState::default();
}

#[cfg(test)]
mod tests {
    use std::sync::MutexGuard;

    use crate::interaction::{ElementId, FocusDomain, FocusedElement};

    use super::*;

    static TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    fn test_guard() -> MutexGuard<'static, ()> {
        TEST_LOCK
            .get_or_init(|| Mutex::new(()))
            .lock()
            .expect("window focus test mutex poisoned")
    }

    fn target(id: ElementId) -> FocusedElement {
        FocusedElement::new(FocusDomain::Main, id, vec![0])
    }

    #[test]
    fn focused_element_tracks_only_current_window() {
        let _guard = test_guard();
        reset_focus_state_for_tests();
        let first_window = WindowSessionId::next();
        let second_window = WindowSessionId::next();
        let first_target = target(ElementId::new());
        let second_target = target(ElementId::new());

        set_current_window(Some(first_window));
        set_focused_element(second_window, Some(second_target));
        assert!(focused_element_globally().is_none());

        set_focused_element(first_window, Some(first_target.clone()));
        assert_eq!(current_window_session(), Some(first_window));
        assert_eq!(
            focused_element_globally(),
            Some(GlobalFocusedElement {
                session_id: first_window,
                target: first_target,
            })
        );
    }

    #[test]
    fn clearing_window_focus_removes_matching_global_snapshot() {
        let _guard = test_guard();
        reset_focus_state_for_tests();
        let first_window = WindowSessionId::next();
        let second_window = WindowSessionId::next();
        let first_target = target(ElementId::new());

        set_current_window(Some(first_window));
        set_focused_element(first_window, Some(first_target));

        clear_window_focus_state(second_window);
        assert_eq!(current_window_session(), Some(first_window));
        assert!(focused_element_globally().is_some());

        clear_window_focus_state(first_window);
        assert!(current_window_session().is_none());
        assert!(focused_element_globally().is_none());
    }
}
