//! [`FormControl<T>`] — a typed reactive leaf control.
//!
//! Holds a typed value `T`, a parallel raw-text view (`Observable<String>`),
//! a chain of synchronous and (optional) asynchronous validators, and
//! observable streams for value, status, errors, touched, and dirty
//! state. Cheap to clone (Arc-backed).
//!
//! The control is constructible without a [`BuildContext`] — it lives
//! happily in app state, element state, or even a `static`. To render
//! it as a [`TextField`](crate::component::TextField), use the
//! [`form_text_field`](super::text_field_adapter::form_text_field)
//! adapter.

use std::fmt::Display;
use std::str::FromStr;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::state::Observable;

use super::error::{ValidationError, ValidationErrorParams};
use super::status::{FormStatus, UpdateOn};
use super::validator::Validator;

type DynParser<T> = Arc<dyn Fn(&str) -> Result<T, ValidationError> + Send + Sync>;
type DynFormatter<T> = Arc<dyn Fn(&T) -> String + Send + Sync>;
type DynValidChange<T> = Arc<dyn Fn(&T) + Send + Sync>;

/// Internal storage shared by all clones of a [`FormControl<T>`].
struct FormControlInner<T> {
    value: Observable<Option<T>>,
    text: Observable<String>,
    status: Observable<FormStatus>,
    errors: Observable<Vec<ValidationError>>,
    touched: Observable<bool>,
    dirty: Observable<bool>,
    disabled: Observable<bool>,

    parser: DynParser<T>,
    formatter: DynFormatter<T>,
    validators: RwLock<Vec<Arc<dyn Validator<T>>>>,
    update_on: RwLock<UpdateOn>,
    valid_change_listeners: RwLock<Vec<DynValidChange<T>>>,
    last_emitted: RwLock<Option<T>>,
}

/// Typed reactive form control.
///
/// `T` is the parsed domain type. The text view is always `String`; the
/// configured parser bridges `&str → Result<T, ValidationError>`.
///
/// `FormControl<T>` is cheap to clone (`Arc`-backed). Builder methods
/// mutate the shared inner state, so chaining is safe even after a
/// clone — every observer sees the same set of validators / callbacks /
/// modes.
pub struct FormControl<T> {
    inner: Arc<FormControlInner<T>>,
}

impl<T> Clone for FormControl<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> FormControl<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Build a new control with the given initial typed value, a
    /// parser, and a formatter.
    ///
    /// The parser converts user-entered text into either a parsed `T`
    /// or a [`ValidationError`] with code `"parse"` (or any custom
    /// code the parser chooses).
    ///
    /// The formatter renders a typed value back into a string for the
    /// text view — used on construction and on every programmatic
    /// `set_value` / `reset`.
    pub fn new<P, F>(initial: T, parser: P, formatter: F) -> Self
    where
        P: Fn(&str) -> Result<T, ValidationError> + Send + Sync + 'static,
        F: Fn(&T) -> String + Send + Sync + 'static,
    {
        let formatter: DynFormatter<T> = Arc::new(formatter);
        let parser: DynParser<T> = Arc::new(parser);
        let initial_text = formatter(&initial);

        Self {
            inner: Arc::new(FormControlInner {
                value: Observable::new(Some(initial.clone())),
                text: Observable::new(initial_text),
                status: Observable::new(FormStatus::Valid),
                errors: Observable::new(Vec::new()),
                touched: Observable::new(false),
                dirty: Observable::new(false),
                disabled: Observable::new(false),
                parser,
                formatter,
                validators: RwLock::new(Vec::new()),
                update_on: RwLock::new(UpdateOn::Blur),
                valid_change_listeners: RwLock::new(Vec::new()),
                last_emitted: RwLock::new(Some(initial)),
            }),
        }
    }

    /// Convenience constructor for `T: FromStr + Display`.
    ///
    /// The default parser converts via `T::from_str` and produces a
    /// `ValidationError { code: "parse", … }` on failure. The default
    /// formatter uses `Display`.
    pub fn from_str_display(initial: T) -> Self
    where
        T: FromStr + Display,
        <T as FromStr>::Err: Display,
    {
        Self::new(
            initial,
            |s: &str| {
                T::from_str(s).map_err(|err| {
                    let actual = s.to_string();
                    ValidationError::new("parse", format!("not a valid number: {err}")).with_params(
                        ValidationErrorParams {
                            actual: Some(actual),
                            ..ValidationErrorParams::default()
                        },
                    )
                })
            },
            |v: &T| v.to_string(),
        )
    }

    /// Append a validator. Validators run in insertion order; the first
    /// failure decides the status code, but ALL failures are surfaced
    /// via [`errors`](Self::errors).
    #[must_use]
    pub fn validator<V: Validator<T>>(self, v: V) -> Self {
        self.inner.validators.write().push(Arc::new(v));
        self.run_pipeline(false);
        self
    }

    /// Configure when re-parse + re-validate run and when
    /// `on_valid_change` listeners fire.
    ///
    /// Default: [`UpdateOn::Blur`].
    #[must_use]
    pub fn update_on(self, mode: UpdateOn) -> Self {
        *self.inner.update_on.write() = mode;
        self
    }

    /// Register a callback that fires every time the typed value
    /// transitions to a *new* valid value.
    ///
    /// "New" means the value passed `PartialEq` is different from the
    /// last emitted. Fires on commit (blur or explicit), programmatic
    /// `set_value`, and on every keystroke in
    /// [`UpdateOn::Change`](UpdateOn::Change) mode. Does not fire on
    /// [`reset`](Self::reset).
    ///
    /// Stored inside the control's shared inner state, so the callback
    /// stays alive for the control's lifetime. Use this for "bridge to
    /// gRPC / store / side-effect" wiring; no `Subscription` to
    /// juggle.
    #[must_use]
    pub fn on_valid_change<F>(self, callback: F) -> Self
    where
        F: Fn(&T) + Send + Sync + 'static,
    {
        self.inner
            .valid_change_listeners
            .write()
            .push(Arc::new(callback));
        self
    }
}

// --- read-only observable accessors ---

impl<T> FormControl<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Typed value observable. `None` while parse is failing.
    #[inline]
    pub fn value(&self) -> Observable<Option<T>> {
        self.inner.value.clone()
    }

    /// Raw text observable. Always updates on every input keystroke,
    /// regardless of [`UpdateOn`].
    #[inline]
    pub fn text(&self) -> Observable<String> {
        self.inner.text.clone()
    }

    /// Aggregate validity.
    #[inline]
    pub fn status(&self) -> Observable<FormStatus> {
        self.inner.status.clone()
    }

    /// Current errors keyed by [`ValidationError::code`].
    #[inline]
    pub fn errors(&self) -> Observable<Vec<ValidationError>> {
        self.inner.errors.clone()
    }

    /// Convenience: first error, derived via [`Observable::map`].
    #[inline]
    pub fn first_error(&self) -> Observable<Option<ValidationError>> {
        self.inner.errors.map(|errs| errs.first().cloned())
    }

    /// `true` once the user has blurred the control at least once.
    /// Inline-error UIs typically show only when `touched && Invalid`.
    #[inline]
    pub fn touched(&self) -> Observable<bool> {
        self.inner.touched.clone()
    }

    /// `true` once the user has typed into the control at least once.
    #[inline]
    pub fn dirty(&self) -> Observable<bool> {
        self.inner.dirty.clone()
    }

    /// Disabled flag.
    #[inline]
    pub fn is_disabled(&self) -> Observable<bool> {
        self.inner.disabled.clone()
    }

    /// Synchronous snapshot of [`value`](Self::value).
    #[inline]
    pub fn peek_value(&self) -> Option<T> {
        self.inner.value.peek()
    }

    /// Synchronous snapshot of [`text`](Self::text).
    #[inline]
    pub fn peek_text(&self) -> String {
        self.inner.text.peek()
    }

    /// Synchronous snapshot of [`status`](Self::status).
    #[inline]
    pub fn peek_status(&self) -> FormStatus {
        self.inner.status.peek()
    }

    /// Synchronous snapshot of the current update-on policy.
    #[inline]
    pub fn peek_update_on(&self) -> UpdateOn {
        *self.inner.update_on.read()
    }
}

// --- mutators ---

impl<T> FormControl<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Process user-entered text (from a TextField's `on_change`).
    ///
    /// Always updates [`text`](Self::text) and marks the control
    /// [`dirty`](Self::dirty). Re-runs the parse + validate pipeline if
    /// the update mode is [`UpdateOn::Change`]; otherwise defers the
    /// pipeline until [`commit`](Self::commit) (typically called from
    /// `on_blur`).
    pub fn handle_text_input(&self, new_text: &str) {
        if self.inner.disabled.peek() {
            return;
        }
        if self.inner.text.peek() != new_text {
            self.inner.text.set(new_text.to_string());
        }
        if !self.inner.dirty.peek() {
            self.inner.dirty.set(true);
        }
        if matches!(*self.inner.update_on.read(), UpdateOn::Change) {
            self.run_pipeline(true);
        }
    }

    /// Programmatically set the typed value.
    ///
    /// Re-formats the text view, re-validates, and (unlike user input)
    /// does NOT mark the control dirty or touched. Fires
    /// `on_valid_change` listeners if the new value passes validation
    /// AND differs from the last emitted value.
    pub fn set_value(&self, value: T) {
        if self.inner.disabled.peek() {
            return;
        }
        let formatted = (self.inner.formatter)(&value);
        self.inner.text.set(formatted);
        self.inner.value.set(Some(value.clone()));
        self.run_validators(&value);
    }

    /// Reset to a new initial value.
    ///
    /// Clears [`touched`](Self::touched), [`dirty`](Self::dirty), and
    /// any errors. Does NOT fire `on_valid_change` (callers are
    /// expected to use `reset` for programmatic seeding, not for
    /// announcing a change).
    pub fn reset(&self, value: T) {
        let formatted = (self.inner.formatter)(&value);
        self.inner.text.set(formatted);
        self.inner.value.set(Some(value.clone()));
        self.inner.touched.set(false);
        self.inner.dirty.set(false);
        self.inner.errors.set(Vec::new());
        self.inner.status.set(FormStatus::Valid);
        *self.inner.last_emitted.write() = Some(value);
    }

    /// Force a parse + validate cycle now.
    ///
    /// Use this from a TextField's `on_blur` callback (the
    /// [adapter](super::text_field_adapter) does so automatically), or
    /// from a parent form's submit handler.
    pub fn commit(&self) {
        if self.inner.disabled.peek() {
            return;
        }
        self.run_pipeline(true);
    }

    /// Mark the control as touched. Idempotent.
    pub fn mark_touched(&self) {
        if !self.inner.touched.peek() {
            self.inner.touched.set(true);
        }
    }

    /// Set the disabled flag. Disabled controls always report
    /// [`FormStatus::Valid`] and ignore text input / commit / set_value.
    pub fn set_disabled(&self, disabled: bool) {
        self.inner.disabled.set(disabled);
        if disabled {
            self.inner.status.set(FormStatus::Valid);
            self.inner.errors.set(Vec::new());
        } else {
            self.run_pipeline(false);
        }
    }
}

// --- internal pipeline ---

impl<T> FormControl<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Re-parse the current text, run all validators, update
    /// status/errors/value, and (if `emit_valid` is true and the new
    /// value differs from the last emitted) fire `on_valid_change`
    /// listeners.
    fn run_pipeline(&self, emit_valid: bool) {
        if self.inner.disabled.peek() {
            return;
        }
        let text_snapshot = self.inner.text.peek();
        match (self.inner.parser)(&text_snapshot) {
            Ok(parsed) => {
                let errors = self.collect_errors(&parsed);
                if errors.is_empty() {
                    self.inner.value.set(Some(parsed.clone()));
                    self.inner.errors.set(Vec::new());
                    self.inner.status.set(FormStatus::Valid);
                    if emit_valid {
                        self.emit_valid_change(parsed);
                    }
                } else {
                    // Parse worked but a validator failed — value is
                    // technically a parsed `T` but we still expose
                    // `None` so consumers can rely on `value().peek()`
                    // matching the validity gate.
                    self.inner.value.set(None);
                    self.inner.errors.set(errors);
                    self.inner.status.set(FormStatus::Invalid);
                }
            }
            Err(err) => {
                self.inner.value.set(None);
                self.inner.errors.set(vec![err]);
                self.inner.status.set(FormStatus::Invalid);
            }
        }
    }

    /// Run validators on an already-parsed value (used by
    /// [`set_value`](Self::set_value), which bypasses the text parser).
    fn run_validators(&self, parsed: &T) {
        let errors = self.collect_errors(parsed);
        if errors.is_empty() {
            self.inner.errors.set(Vec::new());
            self.inner.status.set(FormStatus::Valid);
            self.emit_valid_change(parsed.clone());
        } else {
            self.inner.value.set(None);
            self.inner.errors.set(errors);
            self.inner.status.set(FormStatus::Invalid);
        }
    }

    fn collect_errors(&self, value: &T) -> Vec<ValidationError> {
        let validators = self.inner.validators.read();
        let mut errors = Vec::with_capacity(validators.len());
        for v in validators.iter() {
            if let Some(err) = v.validate(value) {
                errors.push(err);
            }
        }
        errors
    }

    fn emit_valid_change(&self, value: T) {
        let mut last = self.inner.last_emitted.write();
        if last.as_ref() == Some(&value) {
            return;
        }
        *last = Some(value.clone());
        drop(last);
        let listeners: Vec<DynValidChange<T>> = self
            .inner
            .valid_change_listeners
            .read()
            .iter()
            .cloned()
            .collect();
        for listener in listeners {
            listener(&value);
        }
    }
}

/// Type-erased control handle used by [`FormGroup`](super::FormGroup)
/// roll-ups.
///
/// Implemented by [`FormControl<T>`], [`FormGroup<S>`](super::FormGroup),
/// and [`FormArray<T>`](super::FormArray) so a group can subscribe
/// uniformly to its children's status/touched/dirty/errors streams
/// without naming each child's concrete `T`.
pub trait AnyFormControl: Send + Sync {
    /// Status observable.
    fn any_status(&self) -> Observable<FormStatus>;
    /// Touched observable.
    fn any_touched(&self) -> Observable<bool>;
    /// Dirty observable.
    fn any_dirty(&self) -> Observable<bool>;
    /// Errors keyed by a `field.path` prefix (empty for leaves).
    fn any_errors(&self, path: &str) -> Vec<(String, ValidationError)>;
    /// Recursively reset state. Leaves call `reset(initial)` for the
    /// caller-provided initial; for groups/arrays this is a no-op
    /// recursion that calls each child's [`AnyFormControl::any_reset`].
    fn any_reset(&self);
    /// Mark touched recursively.
    fn any_mark_touched(&self);
    /// Force commit recursively.
    fn any_commit(&self);
}

impl<T> AnyFormControl for FormControl<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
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
        let path = path.to_string();
        self.errors()
            .peek()
            .into_iter()
            .map(|e| (path.clone(), e))
            .collect()
    }
    fn any_reset(&self) {
        // Leaves can't reset themselves to a typed value without one
        // being supplied. Reset the auxiliary flags only; concrete
        // typed reset is the caller's responsibility via
        // [`FormControl::reset`].
        self.inner.touched.set(false);
        self.inner.dirty.set(false);
        self.inner.errors.set(Vec::new());
        self.inner.status.set(FormStatus::Valid);
    }
    fn any_mark_touched(&self) {
        self.mark_touched();
    }
    fn any_commit(&self) {
        self.commit();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms::Validators;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn speed_control() -> FormControl<f32> {
        FormControl::<f32>::from_str_display(1.0)
            .validator(Validators::finite_f32())
            .validator(Validators::min(0.0_f32))
    }

    #[test]
    fn new_seeds_value_text_and_status() {
        let c = FormControl::<f32>::from_str_display(2.5);
        assert_eq!(c.peek_value(), Some(2.5));
        assert_eq!(c.peek_text(), "2.5");
        assert_eq!(c.peek_status(), FormStatus::Valid);
        assert!(c.errors().peek().is_empty());
        assert!(!c.touched().peek());
        assert!(!c.dirty().peek());
    }

    #[test]
    fn validator_chain_is_applied_at_construction() {
        let c = FormControl::<f32>::from_str_display(-1.0).validator(Validators::min(0.0_f32));
        assert_eq!(c.peek_status(), FormStatus::Invalid);
        assert_eq!(c.peek_value(), None);
        assert_eq!(c.errors().peek()[0].code, "min");
    }

    #[test]
    fn handle_text_input_blur_mode_defers_pipeline() {
        let c = speed_control();
        // Initial state: Valid, value=1.0
        c.handle_text_input("-1");
        // No pipeline run yet (UpdateOn::Blur)
        assert_eq!(c.peek_status(), FormStatus::Valid);
        assert_eq!(c.peek_value(), Some(1.0));
        assert!(c.dirty().peek(), "any typing marks dirty");
        // commit runs the pipeline
        c.commit();
        assert_eq!(c.peek_status(), FormStatus::Invalid);
        assert_eq!(c.peek_value(), None);
    }

    #[test]
    fn handle_text_input_change_mode_runs_pipeline_immediately() {
        let c = speed_control().update_on(UpdateOn::Change);
        c.handle_text_input("2.5");
        assert_eq!(c.peek_value(), Some(2.5));
        assert_eq!(c.peek_status(), FormStatus::Valid);
        c.handle_text_input("abc");
        assert_eq!(c.peek_value(), None);
        assert_eq!(c.peek_status(), FormStatus::Invalid);
    }

    #[test]
    fn parse_failure_marks_invalid_with_code_parse() {
        let c = speed_control();
        c.handle_text_input("abc");
        c.commit();
        assert_eq!(c.peek_status(), FormStatus::Invalid);
        let errs = c.errors().peek();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "parse");
    }

    #[test]
    fn parse_recovery_marks_valid() {
        let c = speed_control();
        c.handle_text_input("abc");
        c.commit();
        c.handle_text_input("2.5");
        c.commit();
        assert_eq!(c.peek_status(), FormStatus::Valid);
        assert_eq!(c.peek_value(), Some(2.5));
    }

    #[test]
    fn validator_failure_marks_invalid_but_parse_succeeded() {
        let c = speed_control();
        c.handle_text_input("-0.5");
        c.commit();
        assert_eq!(c.peek_status(), FormStatus::Invalid);
        let errs = c.errors().peek();
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "min");
    }

    #[test]
    fn multiple_validators_all_failures_reported() {
        let c = FormControl::<f32>::from_str_display(0.0)
            .validator(Validators::min(1.0_f32))
            .validator(Validators::max(10.0_f32));
        c.handle_text_input("15");
        c.commit();
        let errs = c.errors().peek();
        // 15 violates max (15 > 10) but not min.
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "max");
    }

    #[test]
    fn mark_touched_idempotent() {
        let c = speed_control();
        assert!(!c.touched().peek());
        c.mark_touched();
        assert!(c.touched().peek());
        c.mark_touched();
        assert!(c.touched().peek());
    }

    #[test]
    fn dirty_flips_on_first_input_only() {
        let c = speed_control();
        assert!(!c.dirty().peek());
        c.handle_text_input("2");
        assert!(c.dirty().peek());
        c.handle_text_input("3"); // second change
        assert!(c.dirty().peek());
    }

    #[test]
    fn reset_clears_touched_dirty_errors_and_repopulates_value() {
        let c = speed_control();
        c.handle_text_input("abc");
        c.commit();
        c.mark_touched();
        assert!(c.dirty().peek());
        assert!(c.touched().peek());
        assert_eq!(c.peek_status(), FormStatus::Invalid);

        c.reset(2.5);
        assert!(!c.dirty().peek());
        assert!(!c.touched().peek());
        assert!(c.errors().peek().is_empty());
        assert_eq!(c.peek_status(), FormStatus::Valid);
        assert_eq!(c.peek_value(), Some(2.5));
        assert_eq!(c.peek_text(), "2.5");
    }

    #[test]
    fn set_value_writes_text_and_value_but_does_not_dirty() {
        let c = speed_control();
        c.set_value(3.5);
        assert_eq!(c.peek_value(), Some(3.5));
        assert_eq!(c.peek_text(), "3.5");
        assert!(!c.dirty().peek());
        assert!(!c.touched().peek());
    }

    #[test]
    fn set_value_fires_on_valid_change_when_different() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let c = speed_control().on_valid_change(move |v: &f32| {
            assert_eq!(*v, 3.5);
            calls_clone.fetch_add(1, Ordering::SeqCst);
        });
        c.set_value(3.5);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn on_valid_change_dedups_equal_values() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let c = speed_control().on_valid_change(move |_| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
        });
        // Initial value 1.0 was emitted into last_emitted at construction.
        c.set_value(1.0);
        // Equal — no callback fire.
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        c.set_value(2.0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        c.set_value(2.0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        c.set_value(3.0);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn commit_in_blur_mode_fires_on_valid_change() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let c = speed_control().on_valid_change(move |v: &f32| {
            assert_eq!(*v, 4.0);
            calls_clone.fetch_add(1, Ordering::SeqCst);
        });
        c.handle_text_input("4");
        // Still in Blur mode — no callback yet.
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        c.commit();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn change_mode_fires_on_valid_change_per_keystroke() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let c = speed_control()
            .update_on(UpdateOn::Change)
            .on_valid_change(move |_| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
            });
        c.handle_text_input("2");
        c.handle_text_input("3");
        // Two valid value transitions.
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn change_mode_does_not_fire_for_invalid_text() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let c = speed_control()
            .update_on(UpdateOn::Change)
            .on_valid_change(move |_| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
            });
        c.handle_text_input("abc");
        c.handle_text_input("-1");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn disabled_reports_valid_and_ignores_input() {
        let c = speed_control();
        c.set_disabled(true);
        assert_eq!(c.peek_status(), FormStatus::Valid);
        c.handle_text_input("-99");
        // Disabled controls swallow input.
        assert_eq!(c.peek_text(), "1");
        assert_eq!(c.peek_status(), FormStatus::Valid);
    }

    #[test]
    fn disabled_then_enabled_re_runs_pipeline() {
        let c = speed_control();
        c.handle_text_input("-1");
        c.set_disabled(true);
        assert_eq!(c.peek_status(), FormStatus::Valid);
        c.set_disabled(false);
        // Pipeline re-runs on the current text snapshot, which is "-1".
        // Wait: we swallowed the -1 input while disabled... actually the
        // disabled gate is on handle_text_input, but we set disabled
        // AFTER typing. The text is still "-1" at this point.
        assert_eq!(c.peek_text(), "-1");
        assert_eq!(c.peek_status(), FormStatus::Invalid);
    }

    #[test]
    fn clone_shares_state() {
        let c1 = speed_control();
        let c2 = c1.clone();
        c1.handle_text_input("5");
        c1.commit();
        assert_eq!(c2.peek_value(), Some(5.0));
    }

    #[test]
    fn first_error_is_derived_observable() {
        let c = speed_control();
        assert_eq!(c.first_error().peek(), None);
        c.handle_text_input("abc");
        c.commit();
        let first = c.first_error().peek().expect("expected error");
        assert_eq!(first.code, "parse");
    }
}
