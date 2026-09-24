//! [`FormGroup<S>`] — struct-shaped composite of typed form controls.
//!
//! The caller provides a state type `S` whose fields are
//! [`FormControl<T>`], [`FormGroup<U>`], or [`FormArray<T>`].
//! Implement [`FormGroupState`] by hand, or derive it via
//! `#[derive(FormGroupState)]` from `kui-macros`.
//!
//! ```ignore
//! use kui::forms::{FormControl, FormGroup, FormGroupState};
//!
//! #[derive(FormGroupState)]
//! struct LoginForm {
//!     username: FormControl<String>,
//!     password: FormControl<String>,
//! }
//!
//! let group = FormGroup::new(LoginForm {
//!     username: FormControl::new(String::new(), ..., ...),
//!     password: FormControl::new(String::new(), ..., ...),
//! });
//! group.status(); // Observable<FormStatus>
//! ```

use std::sync::Arc;

use parking_lot::RwLock;

use crate::state::{Observable, Subscription};

use super::control::AnyFormControl;
use super::error::ValidationError;
use super::status::FormStatus;

/// Implement on a struct whose fields are form controls / groups /
/// arrays to make it usable as the parameter of [`FormGroup<S>`].
///
/// `visit` is called by [`FormGroup`] at construction time with the
/// **field name** and a `&dyn AnyFormControl` reference for each
/// child. The framework uses the field name as the error-path prefix.
///
/// Most users will derive this trait via `#[derive(FormGroupState)]`
/// from `kui-macros` rather than implement it by hand.
pub trait FormGroupState: Send + Sync + 'static {
    /// Visit each child once with its declared field name.
    fn visit(&self, visit: &mut dyn FnMut(&str, &dyn AnyFormControl));
}

struct FormGroupInner<S: FormGroupState> {
    state: S,
    status: Observable<FormStatus>,
    touched: Observable<bool>,
    dirty: Observable<bool>,
    /// Held to keep child subscriptions alive for the group's lifetime.
    _subscriptions: RwLock<Vec<Subscription>>,
}

/// Struct-shaped composite. Status, touched, and dirty roll up across
/// every child returned by [`FormGroupState::visit`].
pub struct FormGroup<S: FormGroupState> {
    inner: Arc<FormGroupInner<S>>,
}

impl<S: FormGroupState> Clone for FormGroup<S> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<S: FormGroupState> FormGroup<S> {
    /// Build a group around the given state.
    pub fn new(state: S) -> Self {
        let inner = Arc::new(FormGroupInner {
            state,
            status: Observable::new(FormStatus::Valid),
            touched: Observable::new(false),
            dirty: Observable::new(false),
            _subscriptions: RwLock::new(Vec::new()),
        });
        let group = Self { inner };
        group.rewire();
        group
    }

    /// Borrow the underlying state struct — read child controls
    /// directly via their typed fields.
    pub fn state(&self) -> &S {
        &self.inner.state
    }

    /// Roll-up status observable.
    pub fn status(&self) -> Observable<FormStatus> {
        self.inner.status.clone()
    }

    /// `true` if ANY descendant is touched.
    pub fn touched(&self) -> Observable<bool> {
        self.inner.touched.clone()
    }

    /// `true` if ANY descendant is dirty.
    pub fn dirty(&self) -> Observable<bool> {
        self.inner.dirty.clone()
    }

    /// Flatten every descendant's errors with a `field.path` prefix.
    pub fn peek_errors(&self) -> Vec<(String, ValidationError)> {
        let mut out = Vec::new();
        self.inner.state.visit(&mut |name, child| {
            for (suffix, err) in child.any_errors(name) {
                out.push((suffix, err));
            }
        });
        out
    }

    /// Recursively clear `touched` / `dirty` / `errors` on every leaf.
    /// (Typed values are not reset — leaves keep whatever they hold.)
    pub fn reset(&self) {
        self.inner.state.visit(&mut |_, child| {
            child.any_reset();
        });
        self.recompute();
    }

    /// Mark every descendant `touched`.
    pub fn mark_all_touched(&self) {
        self.inner.state.visit(&mut |_, child| {
            child.any_mark_touched();
        });
        self.recompute();
    }

    /// Force a commit on every descendant. After return, every leaf
    /// has run its parse + validate pipeline.
    pub fn submit(&self) {
        self.inner.state.visit(&mut |_, child| {
            child.any_commit();
        });
        self.recompute();
    }

    // --- internal ---

    fn rewire(&self) {
        let mut subs = Vec::new();
        self.inner.state.visit(&mut |_, child| {
            let g = self.clone();
            subs.push(child.any_status().subscribe_changes(move |_| g.recompute()));
            let g = self.clone();
            subs.push(
                child
                    .any_touched()
                    .subscribe_changes(move |_| g.recompute()),
            );
            let g = self.clone();
            subs.push(child.any_dirty().subscribe_changes(move |_| g.recompute()));
        });
        *self.inner._subscriptions.write() = subs;
        self.recompute();
    }

    fn recompute(&self) {
        let mut any_pending = false;
        let mut any_invalid = false;
        let mut any_touched = false;
        let mut any_dirty = false;
        self.inner.state.visit(&mut |_, child| {
            match child.any_status().peek() {
                FormStatus::Pending => any_pending = true,
                FormStatus::Invalid => any_invalid = true,
                FormStatus::Valid => {}
            }
            if child.any_touched().peek() {
                any_touched = true;
            }
            if child.any_dirty().peek() {
                any_dirty = true;
            }
        });
        let status = if any_pending {
            FormStatus::Pending
        } else if any_invalid {
            FormStatus::Invalid
        } else {
            FormStatus::Valid
        };
        self.inner.status.set(status);
        self.inner.touched.set(any_touched);
        self.inner.dirty.set(any_dirty);
    }
}

impl<S: FormGroupState> AnyFormControl for FormGroup<S> {
    fn any_status(&self) -> Observable<FormStatus> {
        self.status()
    }
    fn any_touched(&self) -> Observable<bool> {
        self.touched()
    }
    fn any_dirty(&self) -> Observable<bool> {
        self.dirty()
    }
    fn any_errors(&self, path: &str) -> Vec<(String, ValidationError)> {
        let mut out = Vec::new();
        self.inner.state.visit(&mut |name, child| {
            let child_path = if path.is_empty() {
                name.to_string()
            } else {
                format!("{path}.{name}")
            };
            for (suffix, err) in child.any_errors(&child_path) {
                out.push((suffix, err));
            }
        });
        out
    }
    fn any_reset(&self) {
        self.reset();
    }
    fn any_mark_touched(&self) {
        self.mark_all_touched();
    }
    fn any_commit(&self) {
        self.submit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms::{FormArray, FormControl, Validators};

    struct LoginForm {
        username: FormControl<String>,
        password: FormControl<String>,
    }

    impl FormGroupState for LoginForm {
        fn visit(&self, visit: &mut dyn FnMut(&str, &dyn AnyFormControl)) {
            visit("username", &self.username);
            visit("password", &self.password);
        }
    }

    fn login(initial_user: &str, initial_pass: &str) -> FormGroup<LoginForm> {
        FormGroup::new(LoginForm {
            username: FormControl::<String>::new(
                initial_user.to_string(),
                |s: &str| Ok(s.to_string()),
                |v: &String| v.clone(),
            )
            .validator(Validators::required_str()),
            password: FormControl::<String>::new(
                initial_pass.to_string(),
                |s: &str| Ok(s.to_string()),
                |v: &String| v.clone(),
            )
            .validator(Validators::required_str())
            .validator(Validators::min_length(6)),
        })
    }

    #[test]
    fn empty_group_is_valid() {
        struct Empty;
        impl FormGroupState for Empty {
            fn visit(&self, _: &mut dyn FnMut(&str, &dyn AnyFormControl)) {}
        }
        let g = FormGroup::new(Empty);
        assert_eq!(g.status().peek(), FormStatus::Valid);
        assert!(!g.touched().peek());
        assert!(!g.dirty().peek());
    }

    #[test]
    fn invalid_child_makes_group_invalid() {
        let g = login("", "");
        assert_eq!(g.status().peek(), FormStatus::Invalid);
    }

    #[test]
    fn group_recomputes_on_child_status_change() {
        let g = login("", "");
        assert_eq!(g.status().peek(), FormStatus::Invalid);
        g.state().username.reset("admin".to_string());
        // password still invalid; group still invalid.
        assert_eq!(g.status().peek(), FormStatus::Invalid);
        g.state().password.reset("supersecret".to_string());
        assert_eq!(g.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn touched_rolls_up_to_any() {
        let g = login("admin", "supersecret");
        assert!(!g.touched().peek());
        g.state().password.mark_touched();
        assert!(g.touched().peek());
    }

    #[test]
    fn peek_errors_includes_field_paths() {
        let g = login("", "");
        let errors = g.peek_errors();
        // username:required + password:required + password:min_length
        let codes: Vec<(&str, &str)> = errors
            .iter()
            .map(|(path, err)| (path.as_str(), err.code))
            .collect();
        assert!(codes.contains(&("username", "required")));
        assert!(codes.contains(&("password", "required")));
        assert!(codes.contains(&("password", "min_length")));
    }

    #[test]
    fn submit_commits_every_child() {
        let g = login("", "");
        // Children's status was already Invalid at construction. Type new
        // text into one (Blur mode defers commit) and observe submit().
        g.state().username.handle_text_input("admin");
        g.state().password.handle_text_input("supersecret");
        // Without commit, password's parsed-value still reflects last commit
        // (initial ""): no, wait — handle_text_input updated text. The
        // pipeline didn't run. Value is still Some("") because the
        // constructor ran the pipeline on the initial value, leaving
        // Valid -> Invalid -> ... let me reconsider:
        // At construction, run_pipeline isn't called (parse on initial
        // text succeeds + validators run); errors=[required], status=Invalid,
        // value=None. After handle_text_input("admin"), text changes
        // but pipeline is deferred. status=Invalid still.
        assert_eq!(g.status().peek(), FormStatus::Invalid);
        g.submit();
        assert_eq!(g.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn mark_all_touched_propagates() {
        let g = login("admin", "supersecret");
        assert!(!g.state().username.touched().peek());
        assert!(!g.state().password.touched().peek());
        g.mark_all_touched();
        assert!(g.state().username.touched().peek());
        assert!(g.state().password.touched().peek());
    }

    #[test]
    fn nested_groups_roll_up() {
        struct Outer {
            inner: FormGroup<LoginForm>,
            extra: FormControl<f32>,
        }
        impl FormGroupState for Outer {
            fn visit(&self, visit: &mut dyn FnMut(&str, &dyn AnyFormControl)) {
                visit("login", &self.inner);
                visit("extra", &self.extra);
            }
        }
        let outer = FormGroup::new(Outer {
            inner: login("admin", "supersecret"),
            extra: FormControl::<f32>::from_str_display(1.0).validator(Validators::min(0.0_f32)),
        });
        assert_eq!(outer.status().peek(), FormStatus::Valid);
        // Break the nested control.
        outer.state().inner.state().password.reset("x".to_string());
        outer.state().inner.state().password.commit();
        assert_eq!(outer.status().peek(), FormStatus::Invalid);
    }

    #[test]
    fn derive_macro_generates_visit() {
        use crate::forms::FormGroupState as DeriveFormGroupState;

        #[derive(DeriveFormGroupState)]
        struct DerivedLogin {
            username: FormControl<String>,
            password: FormControl<String>,
        }

        let g = FormGroup::new(DerivedLogin {
            username: FormControl::<String>::new(
                String::new(),
                |s: &str| Ok(s.to_string()),
                |v: &String| v.clone(),
            )
            .validator(Validators::required_str()),
            password: FormControl::<String>::new(
                String::new(),
                |s: &str| Ok(s.to_string()),
                |v: &String| v.clone(),
            )
            .validator(Validators::required_str()),
        });
        // Both fields fail required → group is invalid.
        assert_eq!(g.status().peek(), FormStatus::Invalid);
        let errors = g.peek_errors();
        let codes: Vec<&str> = errors.iter().map(|(path, _)| path.as_str()).collect();
        assert!(codes.contains(&"username"));
        assert!(codes.contains(&"password"));
    }

    #[test]
    fn group_with_form_array_rolls_up() {
        struct Wrapper {
            speeds: FormArray<f32>,
        }
        impl FormGroupState for Wrapper {
            fn visit(&self, visit: &mut dyn FnMut(&str, &dyn AnyFormControl)) {
                visit("speeds", &self.speeds);
            }
        }
        let speeds = FormArray::<f32>::new();
        speeds.push(FormControl::<f32>::from_str_display(1.0).validator(Validators::min(0.0_f32)));
        let g = FormGroup::new(Wrapper { speeds });
        assert_eq!(g.status().peek(), FormStatus::Valid);
        g.state().speeds.at(0).expect("expected child").reset(-1.0);
        g.state().speeds.at(0).unwrap().commit();
        assert_eq!(g.status().peek(), FormStatus::Invalid);
    }
}
