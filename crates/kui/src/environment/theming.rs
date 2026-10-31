//! Generic live theme plumbing.
//!
//! KUI owns the propagation, invalidation, and system color-scheme handling.
//! Applications own their concrete palette enum, theme data, and resolver.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use parking_lot::{Mutex, RwLock};

use crate::component::data::TabBarStyle;
use crate::component::primitives::TextFieldStyle;
use crate::composites::{
    ButtonStyle, CheckboxStyle, MenuColors, ProgressBarStyle, RadioButtonStyle, ScrollbarStyle,
    SliderStyle, SpinnerStyle, SwitchStyle,
};
use crate::icon::SymbolPalette;
use crate::layout::Align2;
use crate::responsive::StyleContext;
use crate::style::Color;

/// Foreground defaults inherited by content inside semantic controls.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlContentStyle {
    /// Default foreground color for text and simple vector content.
    pub foreground_color: Color,
    /// Default font size for text content.
    pub font_size: f32,
    /// Opacity multiplier applied by the owning control when disabled.
    pub disabled_opacity: f32,
    /// Default symbol palette for symbol content.
    pub icon_palette: SymbolPalette,
    /// Default text alignment for text content.
    pub text_align: Align2,
}

impl ControlContentStyle {
    /// Create control-content defaults from a foreground color and font size.
    #[inline]
    pub fn new(foreground_color: Color, font_size: f32) -> Self {
        Self {
            foreground_color,
            font_size,
            disabled_opacity: 0.5,
            icon_palette: SymbolPalette::monochrome(foreground_color),
            text_align: Align2::LEFT_TOP,
        }
    }

    /// Override the disabled opacity.
    #[must_use]
    pub fn disabled_opacity(mut self, opacity: f32) -> Self {
        self.disabled_opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Override the inherited symbol palette.
    #[must_use]
    pub fn icon_palette(mut self, palette: SymbolPalette) -> Self {
        self.icon_palette = palette;
        self
    }

    /// Override the inherited text alignment.
    #[must_use]
    pub const fn text_align(mut self, align: Align2) -> Self {
        self.text_align = align;
        self
    }
}

impl Default for ControlContentStyle {
    #[inline]
    fn default() -> Self {
        Self::new(Color::WHITE, 14.0)
    }
}

/// User-facing theme mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ThemeMode {
    /// Follow the operating-system light/dark preference.
    #[default]
    System,
    /// Force the light theme variant.
    Light,
    /// Force the dark theme variant.
    Dark,
}

/// Resolved operating-system color scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SystemColorScheme {
    /// Light system appearance.
    Light,
    /// Dark system appearance.
    #[default]
    Dark,
}

impl ThemeMode {
    /// Resolve this mode against the current system color scheme.
    #[inline]
    pub const fn resolve(self, system: SystemColorScheme) -> SystemColorScheme {
        match self {
            Self::System => system,
            Self::Light => SystemColorScheme::Light,
            Self::Dark => SystemColorScheme::Dark,
        }
    }
}

/// App-owned theme selection.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThemeSelection<P> {
    /// Light/dark/system mode.
    pub mode: ThemeMode,
    /// App-owned palette identifier.
    pub palette: P,
}

impl<P> ThemeSelection<P> {
    /// Create a new theme selection.
    #[inline]
    pub const fn new(mode: ThemeMode, palette: P) -> Self {
        Self { mode, palette }
    }
}

/// App-owned resolver from selection plus system scheme to a concrete theme.
pub type ThemeResolver<P, T> = dyn Fn(&ThemeSelection<P>, SystemColorScheme) -> T + Send + Sync;

type ControlThemeInstaller<T> = dyn Fn(&T, &mut super::Environment) + Send + Sync;

/// Theme defaults consumed by KUI built-in controls.
///
/// Apps opt into this bridge by implementing the trait on their concrete theme
/// type and constructing the controller with [`ThemeController::with_control_theme`].
pub trait KuiControlTheme: Send + Sync {
    /// Default button style.
    fn button(&self) -> ButtonStyle;

    /// Primary button style.
    fn primary_button(&self) -> ButtonStyle;

    /// Destructive button style.
    fn destructive_button(&self) -> ButtonStyle;

    /// Text field style.
    fn text_field(&self) -> TextFieldStyle;

    /// Menu colors.
    fn menu_colors(&self) -> MenuColors;

    /// Tab bar style.
    fn tab_bar(&self) -> TabBarStyle;

    /// Switch / toggle style.
    fn switch(&self) -> SwitchStyle;

    /// Checkbox style. Default returns the framework baseline; themes
    /// override to inject palette-aware colors and sizing.
    #[inline]
    fn checkbox(&self) -> CheckboxStyle {
        CheckboxStyle::default()
    }

    /// Radio button style. See [`Self::checkbox`].
    #[inline]
    fn radio(&self) -> RadioButtonStyle {
        RadioButtonStyle::default()
    }

    /// Slider / stepper style. See [`Self::checkbox`].
    #[inline]
    fn slider(&self) -> SliderStyle {
        SliderStyle::default()
    }

    /// Progress bar style. See [`Self::checkbox`].
    #[inline]
    fn progress_bar(&self) -> ProgressBarStyle {
        ProgressBarStyle::default()
    }

    /// Spinner style. See [`Self::checkbox`].
    #[inline]
    fn spinner(&self) -> SpinnerStyle {
        SpinnerStyle::default()
    }

    /// Scrollbar style. Themes inherit the framework baseline by default
    /// — the grayscale overlay-style scrollbar that ships with kui.
    /// Override to recolor or reshape (corner radii, inset, stroke,
    /// thickness) so scrollbars match the theme's surface palette.
    #[inline]
    fn scrollbar(&self) -> ScrollbarStyle {
        ScrollbarStyle::default()
    }

    /// The theme's single focus-ring definition. See [`FocusRingStyle`].
    ///
    /// Controls and ring-hosting composites resolve their focused chrome
    /// from this one knob so a theme (or a future user setting) can adjust
    /// ring thickness/halo app-wide in one place. Default is the framework
    /// baseline: a 1px line plus a subtle 2px halo.
    #[inline]
    fn focus_ring(&self) -> crate::style::FocusRingStyle {
        crate::style::FocusRingStyle::default()
    }

    /// Context-aware default button style.
    ///
    /// Default impl applies `ctx.control_size`'s rung tokens (font/padding/
    /// min) on top of [`button`](Self::button) for any field the theme left
    /// at the framework baseline (`ButtonStyle::default()`). Themes that
    /// want to pin a specific font/padding/min regardless of rung can set
    /// those fields explicitly in `button()` and the override skips them.
    #[inline]
    fn button_with_context(&self, ctx: &StyleContext) -> ButtonStyle {
        apply_control_size_to_button(self.button(), ctx)
    }

    /// Context-aware primary button style. See [`button_with_context`](Self::button_with_context).
    #[inline]
    fn primary_button_with_context(&self, ctx: &StyleContext) -> ButtonStyle {
        apply_control_size_to_button(self.primary_button(), ctx)
    }

    /// Context-aware destructive button style. See [`button_with_context`](Self::button_with_context).
    #[inline]
    fn destructive_button_with_context(&self, ctx: &StyleContext) -> ButtonStyle {
        apply_control_size_to_button(self.destructive_button(), ctx)
    }

    /// Context-aware text field style.
    #[inline]
    fn text_field_with_context(&self, _ctx: &StyleContext) -> TextFieldStyle {
        self.text_field()
    }

    /// Context-aware menu colors.
    #[inline]
    fn menu_colors_with_context(&self, _ctx: &StyleContext) -> MenuColors {
        self.menu_colors()
    }

    /// Context-aware tab bar style.
    #[inline]
    fn tab_bar_with_context(&self, _ctx: &StyleContext) -> TabBarStyle {
        self.tab_bar()
    }

    /// Context-aware switch / toggle style.
    #[inline]
    fn switch_with_context(&self, _ctx: &StyleContext) -> SwitchStyle {
        self.switch()
    }

    /// Context-aware checkbox style.
    #[inline]
    fn checkbox_with_context(&self, _ctx: &StyleContext) -> CheckboxStyle {
        self.checkbox()
    }

    /// Context-aware radio button style.
    #[inline]
    fn radio_with_context(&self, _ctx: &StyleContext) -> RadioButtonStyle {
        self.radio()
    }

    /// Context-aware slider style.
    #[inline]
    fn slider_with_context(&self, _ctx: &StyleContext) -> SliderStyle {
        self.slider()
    }

    /// Context-aware progress bar style.
    #[inline]
    fn progress_bar_with_context(&self, _ctx: &StyleContext) -> ProgressBarStyle {
        self.progress_bar()
    }

    /// Context-aware spinner style.
    #[inline]
    fn spinner_with_context(&self, _ctx: &StyleContext) -> SpinnerStyle {
        self.spinner()
    }

    /// Context-aware scrollbar style.
    #[inline]
    fn scrollbar_with_context(&self, _ctx: &StyleContext) -> ScrollbarStyle {
        self.scrollbar()
    }
}

/// Apply the rung sizing in `ctx.control_size` to a button style, but only
/// for fields the theme left at the framework baseline. Themes that pin
/// `font_size`/`padding`/`min_size` to non-default values keep them.
fn apply_control_size_to_button(mut style: ButtonStyle, ctx: &StyleContext) -> ButtonStyle {
    let baseline = ButtonStyle::default();
    if (style.font_size - baseline.font_size).abs() < f32::EPSILON {
        style.font_size = ctx.control_size.font_size();
    }
    if style.padding == baseline.padding {
        style.padding = ctx.control_size.padding();
    }
    if style.min_size == baseline.min_size {
        style.min_size = ctx.control_size.min_size();
    }
    style
}

/// One window's theme redraw entry, shared by `refs` handles.
struct ThemeSignalEntry {
    id: u64,
    signal: crate::scheduler::RedrawSignal,
    refs: usize,
}

/// A theme controller's redraw registration (KUI v2 V1).
///
/// Dropping it detaches the signal. Handles for the same window share one
/// entry, so a provider that re-attaches on every rebuild keeps exactly one
/// entry per window.
#[must_use = "dropping a ThemeSignalHandle detaches the theme redraw signal"]
pub struct ThemeSignalHandle {
    signals: Weak<Mutex<Vec<ThemeSignalEntry>>>,
    id: u64,
}

impl Drop for ThemeSignalHandle {
    fn drop(&mut self) {
        let Some(signals) = self.signals.upgrade() else {
            return;
        };
        let removed = {
            let mut entries = signals.lock();
            let Some(index) = entries.iter().position(|entry| entry.id == self.id) else {
                return;
            };
            entries[index].refs -= 1;
            (entries[index].refs == 0).then(|| entries.swap_remove(index))
        };
        // The signal, which holds the window's scheduler, drops after the lock.
        drop(removed);
    }
}

impl std::fmt::Debug for ThemeSignalHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeSignalHandle").finish_non_exhaustive()
    }
}

/// Type-erased theme controller used by windows and providers.
pub trait AnyThemeController: Send + Sync {
    /// Install the currently resolved theme into an environment.
    fn install(&self, env: &mut super::Environment);

    /// Register a window's redraw signal for live theme changes. A change
    /// requests a Rebuild frame. Keep the returned handle; dropping it
    /// detaches the signal. Attaching the same window again shares its entry.
    fn attach_redraw_signal(&self, signal: crate::scheduler::RedrawSignal) -> ThemeSignalHandle;

    /// Monotonic revision that changes whenever resolved visual theme changes.
    ///
    /// Every move of the revision comes with a `Rebuild` request to every
    /// attached signal. `ViewContainer::sync_theme_controller` installs the
    /// theme without asking for a frame on that basis.
    fn revision(&self) -> u64;

    /// Apply a system color-scheme change.
    ///
    /// Returns `true` when the currently resolved theme changed.
    fn set_system_color_scheme(&self, scheme: SystemColorScheme) -> bool;

    /// Current selected mode.
    fn mode(&self) -> ThemeMode;
}

struct ThemeControllerInner<P, T> {
    state: RwLock<ThemeControllerState<P, T>>,
    resolver: Arc<ThemeResolver<P, T>>,
    control_installer: Option<Arc<ControlThemeInstaller<T>>>,
    redraw_signals: Arc<Mutex<Vec<ThemeSignalEntry>>>,
    next_signal_id: AtomicU64,
    revision: AtomicU64,
}

#[derive(Clone)]
struct ThemeControllerState<P, T> {
    selection: ThemeSelection<P>,
    system_scheme: SystemColorScheme,
    resolved: T,
}

/// Live, app-owned theme controller.
#[derive(Clone)]
pub struct ThemeController<P, T> {
    inner: Arc<ThemeControllerInner<P, T>>,
}

impl<P, T> ThemeController<P, T>
where
    P: Clone + PartialEq + Send + Sync + 'static,
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Create a controller from an initial selection and app resolver.
    pub fn new(
        selection: ThemeSelection<P>,
        system_scheme: SystemColorScheme,
        resolver: impl Fn(&ThemeSelection<P>, SystemColorScheme) -> T + Send + Sync + 'static,
    ) -> Self {
        let resolver: Arc<ThemeResolver<P, T>> = Arc::new(resolver);
        let resolved_theme = resolver(&selection, system_scheme);
        Self {
            inner: Arc::new(ThemeControllerInner {
                state: RwLock::new(ThemeControllerState {
                    selection,
                    system_scheme,
                    resolved: resolved_theme,
                }),
                resolver,
                control_installer: None,
                redraw_signals: Arc::new(Mutex::new(Vec::new())),
                next_signal_id: AtomicU64::new(1),
                revision: AtomicU64::new(1),
            }),
        }
    }

    /// Enable KUI built-in control defaults for concrete themes implementing
    /// [`KuiControlTheme`].
    pub fn with_control_theme(self) -> Self
    where
        T: KuiControlTheme,
    {
        let state = self.inner.state.read().clone();
        Self {
            inner: Arc::new(ThemeControllerInner {
                state: RwLock::new(state),
                resolver: self.inner.resolver.clone(),
                control_installer: Some(Arc::new(|theme: &T, env: &mut super::Environment| {
                    let control_theme: Arc<dyn KuiControlTheme> = Arc::new(theme.clone());
                    env.insert(control_theme);
                })),
                redraw_signals: Arc::new(Mutex::new(Vec::new())),
                next_signal_id: AtomicU64::new(1),
                revision: AtomicU64::new(self.revision()),
            }),
        }
    }

    /// Return a type-erased clone for framework storage.
    pub fn erased(&self) -> Arc<dyn AnyThemeController> {
        Arc::new(self.clone())
    }

    /// Current theme selection.
    pub fn selection(&self) -> ThemeSelection<P> {
        self.inner.state.read().selection.clone()
    }

    /// Current resolved theme.
    pub fn resolved(&self) -> T {
        self.inner.state.read().resolved.clone()
    }

    /// Current revision.
    #[inline]
    pub fn revision(&self) -> u64 {
        self.inner.revision.load(Ordering::Acquire)
    }

    /// Attached windows, for tests.
    #[cfg(test)]
    pub(crate) fn redraw_signal_count(&self) -> usize {
        self.inner.redraw_signals.lock().len()
    }

    /// Set a full selection.
    pub fn set_selection(&self, selection: ThemeSelection<P>) {
        self.update_selection(selection);
    }

    /// Set only the mode.
    pub fn set_mode(&self, mode: ThemeMode) {
        let mut selection = self.selection();
        selection.mode = mode;
        self.update_selection(selection);
    }

    /// Set only the app-owned palette.
    pub fn set_palette(&self, palette: P) {
        let mut selection = self.selection();
        selection.palette = palette;
        self.update_selection(selection);
    }

    fn update_selection(&self, selection: ThemeSelection<P>) {
        let mut state = self.inner.state.write();
        if state.selection == selection {
            return;
        }
        let resolved = (self.inner.resolver)(&selection, state.system_scheme);
        state.selection = selection;
        state.resolved = resolved;
        drop(state);
        self.bump_revision_and_notify();
    }

    fn bump_revision_and_notify(&self) {
        self.inner.revision.fetch_add(1, Ordering::AcqRel);
        let signals = self.inner.redraw_signals.lock();
        for entry in signals.iter() {
            entry.signal.notify(crate::frame::Lane::Rebuild);
        }
    }
}

impl<P, T> AnyThemeController for ThemeController<P, T>
where
    P: Clone + PartialEq + Send + Sync + 'static,
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn install(&self, env: &mut super::Environment) {
        let resolved = self.resolved();
        env.insert(resolved.clone());
        if let Some(installer) = &self.inner.control_installer {
            installer(&resolved, env);
        }
    }

    fn attach_redraw_signal(&self, signal: crate::scheduler::RedrawSignal) -> ThemeSignalHandle {
        let mut entries = self.inner.redraw_signals.lock();
        let existing = entries
            .iter()
            .position(|entry| entry.signal.same_window(&signal));
        let id = if let Some(index) = existing {
            entries[index].refs += 1;
            entries[index].id
        } else {
            let id = self.inner.next_signal_id.fetch_add(1, Ordering::Relaxed);
            entries.push(ThemeSignalEntry {
                id,
                signal,
                refs: 1,
            });
            id
        };
        ThemeSignalHandle {
            signals: Arc::downgrade(&self.inner.redraw_signals),
            id,
        }
    }

    fn revision(&self) -> u64 {
        ThemeController::revision(self)
    }

    fn set_system_color_scheme(&self, scheme: SystemColorScheme) -> bool {
        let mut state = self.inner.state.write();
        if state.system_scheme == scheme {
            return false;
        }
        state.system_scheme = scheme;

        if state.selection.mode != ThemeMode::System {
            return false;
        }

        let resolved = (self.inner.resolver)(&state.selection, state.system_scheme);
        if state.resolved == resolved {
            return false;
        }
        state.resolved = resolved;
        drop(state);
        self.bump_revision_and_notify();
        true
    }

    fn mode(&self) -> ThemeMode {
        self.inner.state.read().selection.mode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum Palette {
        A,
        B,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct TestTheme {
        name: &'static str,
    }

    impl KuiControlTheme for TestTheme {
        fn button(&self) -> ButtonStyle {
            ButtonStyle::default()
        }

        fn primary_button(&self) -> ButtonStyle {
            ButtonStyle::primary()
        }

        fn destructive_button(&self) -> ButtonStyle {
            ButtonStyle::destructive()
        }

        fn text_field(&self) -> TextFieldStyle {
            TextFieldStyle::default()
        }

        fn menu_colors(&self) -> MenuColors {
            MenuColors::default()
        }

        fn tab_bar(&self) -> TabBarStyle {
            TabBarStyle::default()
        }

        fn switch(&self) -> SwitchStyle {
            SwitchStyle::default()
        }
    }

    fn controller() -> ThemeController<Palette, TestTheme> {
        ThemeController::new(
            ThemeSelection::new(ThemeMode::System, Palette::A),
            SystemColorScheme::Dark,
            |selection, system| TestTheme {
                name: match (&selection.palette, selection.mode.resolve(system)) {
                    (Palette::A, SystemColorScheme::Dark) => "a-dark",
                    (Palette::A, SystemColorScheme::Light) => "a-light",
                    (Palette::B, SystemColorScheme::Dark) => "b-dark",
                    (Palette::B, SystemColorScheme::Light) => "b-light",
                },
            },
        )
    }

    #[test]
    fn selection_changes_bump_revision_and_resolve_theme() {
        let controller = controller();
        let initial = controller.revision();

        controller.set_palette(Palette::B);

        assert!(controller.revision() > initial);
        assert_eq!(controller.resolved().name, "b-dark");
    }

    #[test]
    fn selection_changes_notify_redraw_subscribers() {
        let controller = controller();
        let h = crate::test_redraw::test_redraw_harness();
        let rx = h.wake;
        let _theme_signal = controller.attach_redraw_signal(h.signal);

        controller.set_palette(Palette::B);

        assert!(!rx.take().is_empty());
    }

    #[test]
    fn same_window_attaches_share_one_entry_and_detach_on_drop() {
        let controller = controller();
        let h = crate::test_redraw::test_redraw_harness();
        let first = controller.attach_redraw_signal(h.signal.clone());
        let second = controller.attach_redraw_signal(h.signal.clone());
        assert_eq!(controller.redraw_signal_count(), 1);
        drop(first);
        assert_eq!(
            controller.redraw_signal_count(),
            1,
            "the second handle keeps the entry"
        );
        drop(second);
        assert_eq!(controller.redraw_signal_count(), 0);
    }

    #[test]
    fn control_theme_controller_installs_theme_and_control_bridge() {
        let controller = controller().with_control_theme();
        let mut env = crate::environment::Environment::new();

        controller.install(&mut env);

        assert_eq!(
            env.app_theme::<TestTheme>().map(|theme| theme.name),
            Some("a-dark")
        );
        assert!(env.control_theme().is_some());
    }

    #[test]
    fn system_change_affects_system_mode_only() {
        let controller = controller();
        controller.set_system_color_scheme(SystemColorScheme::Light);
        assert_eq!(controller.resolved().name, "a-light");

        let revision = controller.revision();
        controller.set_mode(ThemeMode::Dark);
        assert_eq!(controller.resolved().name, "a-dark");
        controller.set_system_color_scheme(SystemColorScheme::Dark);
        assert_eq!(controller.resolved().name, "a-dark");
        assert_eq!(controller.revision(), revision + 1);
    }
}
