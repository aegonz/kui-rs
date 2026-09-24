//! Event, gesture, focus, keyboard, accessibility, lifecycle, and theme modifiers.
//!
//! Provides [`InteractionModifiers`], one slice of the modifier API. See
//! [`super`] for the full surface; importing [`super::ViewExt`]
//! alone is not enough to call these methods — each sub-trait must
//! be in scope.

use crate::component::interactive::{
    AutoFocus, Clickable, CursorArea, Droppable, FocusShortcut, Hoverable, KeyboardCommand,
    LongPressable, Pressable,
};
use std::time::Duration;

use crate::accessibility::AccessibilityRole;
use crate::component::key::Key;
use crate::component::layout::{
    AccessibilityModifier, AllowsHitTesting, ContentShape, Disabled, HitShape, KeyedView,
};
use crate::component::memo::Memo;
use crate::component::theme_provider::ThemeProvider;
use crate::component::traits::View;
use crate::composites::{ContextMenu, MenuItem};
use crate::environment::ThemeController;
use crate::input::{
    Command, CommandBinding, CommandDescriptor, CommandScope, CursorStyle, Shortcut,
};
use crate::layout::{Point, Rect};

/// Event, gesture, focus, keyboard, accessibility, lifecycle, and theme modifiers.
///
/// Auto-implemented for every [`View`]. Importing this trait brings the
/// methods below into scope; importing only [`super::ViewExt`] does not.
pub trait InteractionModifiers: View + Sized {
    /// Add a click handler.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new().on_tap(|| println!("Clicked!"))
    /// ```
    #[inline]
    fn on_tap<F: Fn() + Send + Sync + 'static>(self, f: F) -> Clickable<Self> {
        Clickable::new(self).on_click(f)
    }

    /// Add a double-click handler.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new().on_double_tap(|| println!("Double clicked!"))
    /// ```
    #[inline]
    fn on_double_tap<F: Fn() + Send + Sync + 'static>(self, f: F) -> Clickable<Self> {
        Clickable::new(self).on_double_click(f)
    }

    /// Add single- and double-click handlers as one click recognizer.
    ///
    /// Use this when both gestures apply to the same hit area. Stacking
    /// separate `.on_tap()` and `.on_double_tap()` wrappers also
    /// composes (audit C-012): a wrapper consumes only counts it has a
    /// callback for, so in either stacking order the first click fires
    /// the single-tap callback and the second rapid click fires the
    /// double-tap callback. The single recognizer remains the right
    /// tool when one element owns both, and note there is no
    /// delay-based disambiguation: a double-click runs the single
    /// callback on the first click and the double callback on the
    /// second.
    #[inline]
    fn on_tap_and_double_tap<F, G>(self, single: F, double: G) -> Clickable<Self>
    where
        F: Fn() + Send + Sync + 'static,
        G: Fn() + Send + Sync + 'static,
    {
        Clickable::new(self)
            .on_click(single)
            .on_double_click(double)
    }

    /// Add a hover state change handler.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new().on_hover(|hovered| {
    ///     if hovered { println!("Entered"); }
    /// })
    /// ```
    #[inline]
    fn on_hover<F: Fn(bool) + Send + Sync + 'static>(self, f: F) -> Hoverable<Self> {
        Hoverable::new(self).on_hover_change(f)
    }

    /// Add a press state change handler.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new().on_press_change(|pressed| {
    ///     if pressed { println!("Pressed down"); }
    /// })
    /// ```
    #[inline]
    fn on_press_change<F: Fn(bool) + Send + Sync + 'static>(self, f: F) -> Pressable<Self> {
        Pressable::new(self).on_press_change(f)
    }

    /// Fire `f` when an external file is dropped onto this view from
    /// outside the application (e.g. dragged from Finder / Explorer).
    ///
    /// The callback receives the dropped file path and the
    /// window-local cursor position at drop time. Hit testing follows
    /// the standard event walk, so the deepest matching `.on_drop`
    /// handler wins.
    ///
    /// v1 ships the OS file-drop side only — in-app drag sources
    /// (`.on_drag`) are deferred to a follow-up epic. Cross-process
    /// drag-out (e.g. dragging a row to Finder) is also out of scope
    /// for v1.
    ///
    /// # Example
    ///
    /// ```ignore
    /// VStack::new(...).on_drop(|path, _pos| {
    ///     println!("dropped: {}", path.display());
    /// })
    /// ```
    #[inline]
    fn on_drop<F>(self, f: F) -> Droppable<Self>
    where
        F: Fn(&std::path::PathBuf, Point) + Send + Sync + 'static,
    {
        Droppable::new(self).on_drop(f)
    }

    /// Fire `f` when the user holds a press inside this view's bounds for
    /// longer than `duration`.
    ///
    /// Cancellation matches the host gesture-arena rules: moving more than
    /// ~5px or releasing before `duration` suppresses the gesture.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use std::time::Duration;
    /// RectView::new().on_long_press(Duration::from_millis(500), || {
    ///     println!("long-pressed");
    /// })
    /// ```
    #[inline]
    fn on_long_press<F: Fn() + Send + Sync + 'static>(
        self,
        duration: Duration,
        f: F,
    ) -> LongPressable<Self> {
        LongPressable::new(self).duration(duration).on_long_press(f)
    }

    /// Request a cursor style while hovering this view's interactive content.
    ///
    /// Child elements with their own cursor style still take precedence.
    #[inline]
    fn cursor(self, style: CursorStyle) -> CursorArea<Self> {
        CursorArea::new(self, style)
    }

    /// Request a cursor style based on the local pointer position.
    ///
    /// The resolver receives local coordinates for this view plus its absolute
    /// bounds. Return `Some(style)` for an explicit cursor, or `None` to
    /// inherit from an ancestor/default at that point. Child elements with
    /// their own cursor style still take precedence.
    #[inline]
    fn cursor_at<F>(self, resolve: F) -> CursorArea<Self>
    where
        F: Fn(Point, Rect) -> Option<CursorStyle> + Send + Sync + 'static,
    {
        CursorArea::at(self, resolve)
    }

    /// Declare a keyboard command for this subtree.
    ///
    /// The binding's scope controls whether the command is focused-context,
    /// scene, window, or application. Focused commands are resolved before
    /// scene, window, and application commands.
    #[inline]
    fn keyboard_command<F>(self, binding: CommandBinding, action: F) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        KeyboardCommand::new(self, binding, action)
    }

    /// Focus the first focusable descendant when a keyboard command runs.
    ///
    /// The binding's scope controls whether focus can be requested from the
    /// focused subtree, active scene, current window, or application fallback.
    #[inline]
    fn focus_on_keyboard_command(self, binding: CommandBinding) -> FocusShortcut<Self> {
        FocusShortcut::new(self, binding)
    }

    /// Focus the first focusable descendant once when this wrapper is mounted
    /// or when `enabled` changes from `false` to `true`.
    #[inline]
    fn auto_focus(self, enabled: bool) -> AutoFocus<Self> {
        AutoFocus::new(self, enabled)
    }

    /// Declare a menu-ready command descriptor for this subtree.
    #[inline]
    fn keyboard_command_descriptor<F>(
        self,
        descriptor: CommandDescriptor,
        action: F,
    ) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        KeyboardCommand::from_descriptor(self, descriptor, action)
    }

    /// Declare a focused-context keyboard shortcut for this subtree.
    #[inline]
    fn keyboard_shortcut<F>(
        self,
        command: impl Into<Command>,
        shortcut: Shortcut,
        action: F,
    ) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.keyboard_command(
            CommandBinding::new(command.into(), shortcut).scope(CommandScope::Focused),
            action,
        )
    }

    /// Declare an active-scene keyboard shortcut for this subtree.
    #[inline]
    fn scene_keyboard_shortcut<F>(
        self,
        command: impl Into<Command>,
        shortcut: Shortcut,
        action: F,
    ) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.keyboard_command(
            CommandBinding::new(command.into(), shortcut).scene(),
            action,
        )
    }

    /// Declare a current-window keyboard shortcut.
    #[inline]
    fn window_keyboard_shortcut<F>(
        self,
        command: impl Into<Command>,
        shortcut: Shortcut,
        action: F,
    ) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.keyboard_command(
            CommandBinding::new(command.into(), shortcut).window(),
            action,
        )
    }

    /// Declare an application fallback keyboard shortcut for the active KUI window.
    #[inline]
    fn application_keyboard_shortcut<F>(
        self,
        command: impl Into<Command>,
        shortcut: Shortcut,
        action: F,
    ) -> KeyboardCommand<Self>
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.keyboard_command(
            CommandBinding::new(command.into(), shortcut).application(),
            action,
        )
    }

    /// Disable interaction with the wrapped subtree.
    ///
    /// When `disabled` is true, every event targeted at the subtree is
    /// suppressed (pointer, keyboard, gestures), but the subtree continues
    /// to lay out and render — and it still OCCLUDES: a click on a
    /// disabled control is swallowed, not passed through to content
    /// behind it (SwiftUI/DOM semantics). Hover and press visuals inside
    /// the subtree are suppressed too. Handlers attached OUTSIDE this
    /// modifier (e.g. `content.disabled(true).on_tap(..)`) still fire.
    /// Mirrors SwiftUI's `.disabled(_:)`. See [`Disabled`] for the exact
    /// semantics.
    ///
    /// Visual treatment (greyed-out chrome) is the consumer control's
    /// responsibility today. Combine with `.opacity(0.5)` for the simplest
    /// disabled look.
    ///
    /// # Example
    ///
    /// ```ignore
    /// Button::text("Save").on_tap(save).disabled(!form_valid)
    /// ```
    #[inline]
    fn disabled(self, disabled: bool) -> Disabled<Self> {
        Disabled::new(self, disabled)
    }

    /// Attach an accessible name (label) to this subtree.
    ///
    /// The wrapper is a layout passthrough — measurement, rendering, hit
    /// testing, and focus are unchanged — and produces an accessibility node
    /// above the wrapped content. Use this on any view that should announce
    /// a specific label to assistive technologies, or to give an otherwise
    /// unlabeled visual element (icon-only button, image, custom widget) a
    /// findable name in tests.
    ///
    /// Chains with [`Self::accessibility_role`] and
    /// [`Self::accessibility_value`].
    #[inline]
    fn accessibility_label(self, label: impl Into<String>) -> AccessibilityModifier<Self> {
        AccessibilityModifier::new(self).label(label)
    }

    /// Override the accessibility role for this subtree.
    ///
    /// Defaults to [`AccessibilityRole::Generic`] when only a label or value
    /// is attached. Use this to surface a more specific role to assistive
    /// technologies (e.g. tagging a custom composite as a `Button` or
    /// `SearchField`).
    #[inline]
    fn accessibility_role(self, role: AccessibilityRole) -> AccessibilityModifier<Self> {
        AccessibilityModifier::new(self).role(role)
    }

    /// Attach an accessible value to this subtree.
    ///
    /// Used by editable / valued controls (sliders, progress indicators,
    /// custom gauges) to announce the current value alongside the label.
    #[inline]
    fn accessibility_value(self, value: impl Into<String>) -> AccessibilityModifier<Self> {
        AccessibilityModifier::new(self).value(value)
    }

    /// Attach a stable user-supplied [`Key`] to this view.
    ///
    /// The wrapper is a layout passthrough. It records the key on its
    /// element so the framework — and the [`kui-test`] harness — can
    /// match the wrapped subtree across rebuilds. See the
    /// [`KeyedView`](crate::component::layout::KeyedView) docs for v1
    /// semantics: today the wrapper is consumed by `find_by_key` and by
    /// reconcilers that already match on keys (`ForEach`); tuple-child
    /// reconciliation in `HStack` / `VStack` is positional pending a
    /// follow-up.
    #[inline]
    fn key(self, key: impl Into<Key>) -> KeyedView<Self> {
        KeyedView::new(self, key)
    }

    /// Control whether pointer-class events reach the wrapped subtree.
    ///
    /// When `enabled = false`, the subtree is transparent to pointer hit
    /// testing: clicks and hover pass THROUGH to whatever is spatially
    /// behind it, while keyboard and focus events still flow through to
    /// the subtree. Mirrors SwiftUI's `.allowsHitTesting(_:)`. Use this
    /// for purely decorative overlays that must not steal clicks from
    /// the content beneath.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Sparkline overlay that floats over a button without consuming clicks.
    /// chart.overlay(sparkline.allows_hit_testing(false))
    /// ```
    #[inline]
    fn allows_hit_testing(self, enabled: bool) -> AllowsHitTesting<Self> {
        AllowsHitTesting::new(self, enabled)
    }

    /// Restrict pointer hit testing to a custom shape without affecting paint.
    ///
    /// Pointer-class events (mouse, scroll) outside `shape` return
    /// [`crate::component::EventOutcome::ignored`] so the parent walks past
    /// this subtree as if the wrapper weren't there. Inside `shape`, events
    /// flow normally. Keyboard, focus, and accessibility events bypass the
    /// shape filter and always reach the wrapped subtree.
    ///
    /// Mirrors the hit-test half of SwiftUI's `.contentShape(_:)`. The
    /// path-precise hit test trait (full Bezier shapes, stencil clipping)
    /// lands as part of the Phase 6 renderer work; until then, the available
    /// shapes are rect, inset, and ellipse — enough for chips, pill buttons,
    /// avatar bubbles, and drag handles.
    ///
    /// # Example
    ///
    /// ```ignore
    /// use kui::component::layout::HitShape;
    /// avatar_image.content_shape(HitShape::Ellipse)
    /// ```
    #[inline]
    fn content_shape(self, shape: HitShape) -> ContentShape<Self> {
        ContentShape::new(self, shape)
    }

    /// Override the theme for this view subtree.
    #[inline]
    fn theme<P, T>(self, controller: ThemeController<P, T>) -> ThemeProvider<Self>
    where
        P: Clone + PartialEq + Send + Sync + 'static,
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        ThemeProvider::new(self, controller)
    }

    /// Show a context menu when the wrapped content is right-clicked
    /// (or activated via the platform's secondary-click gesture).
    ///
    /// `items` is invoked once at the call site to produce the
    /// [`MenuItem`] list. To further customize the menu (selection
    /// callback, custom style), chain
    /// [`ContextMenu::on_select`](crate::composites::ContextMenu::on_select)
    /// or
    /// [`ContextMenu::style`](crate::composites::ContextMenu::style)
    /// after this modifier.
    ///
    /// The menu is rendered through kui's unified overlay system
    /// (placement, click-outside dismissal, Esc handling, focus trap,
    /// z-order are all owned by the overlay layer).
    ///
    /// # Example
    ///
    /// ```ignore
    /// tab_view
    ///     .context_menu(|| vec![
    ///         MenuItem::new("rename", "Rename"),
    ///         MenuItem::separator(),
    ///         MenuItem::new("close", "Close Tab").danger(),
    ///     ])
    ///     .on_select(|id| match id {
    ///         "rename" => start_rename(),
    ///         "close" => close_tab(),
    ///         _ => {}
    ///     })
    /// ```
    #[inline]
    fn context_menu<F>(self, items: F) -> ContextMenu<Self>
    where
        F: FnOnce() -> Vec<MenuItem>,
    {
        ContextMenu::new(self, items())
    }

    /// Run a callback exactly once when this view's element is mounted into
    /// the tree.
    ///
    /// Mirrors Flutter's `StatefulWidget.initState`. Use for one-time setup —
    /// spawning supervised tasks, registering observable subscriptions,
    /// requesting initial focus, etc. The callback receives the framework's
    /// [`MountContext`](crate::lifecycle::MountContext) so it can access the
    /// runtime, redraw channel, and per-window services.
    ///
    /// Pair with [`on_unmount`](Self::on_unmount) for resource teardown.
    ///
    /// # Example
    ///
    /// ```ignore
    /// my_view.on_mount(|ctx| {
    ///     ctx.request_redraw(kui::frame::Lane::Rebuild);
    /// })
    /// ```
    #[inline]
    fn on_mount<F>(self, f: F) -> crate::component::data::LifecycleScope<Self>
    where
        F: Fn(&mut crate::lifecycle::MountContext) + Send + Sync + 'static,
    {
        crate::component::data::LifecycleScope::new(self).on_mount(f)
    }

    /// Run a callback exactly once when this view's element is unmounted from
    /// the tree.
    ///
    /// Mirrors Flutter's `State.dispose`. Use for resource teardown — closing
    /// channels, cancelling tasks, dropping subscriptions. The callback
    /// receives a [`LifecycleContext`](crate::lifecycle::LifecycleContext)
    /// which exposes the framework's runtime for spawning detached async
    /// cleanup.
    ///
    /// Pair with [`on_mount`](Self::on_mount) for the setup side.
    #[inline]
    fn on_unmount<F>(self, f: F) -> crate::component::data::LifecycleScope<Self>
    where
        F: Fn(&crate::lifecycle::LifecycleContext) + Send + Sync + 'static,
    {
        crate::component::data::LifecycleScope::new(self).on_unmount(f)
    }

    /// Attach a supervised async task to this view's element lifetime.
    ///
    /// The factory is invoked once at mount time with a
    /// [`CancellationToken`](tokio_util::sync::CancellationToken); the
    /// resulting future is spawned on the framework runtime and
    /// auto-cancelled when the element unmounts. Mirrors SwiftUI's
    /// `.task { ... }`.
    ///
    /// Multiple `.task(...)` modifiers compose — each registered task
    /// spawns independently and unmounts independently. For one-shot
    /// "fire and forget" work that doesn't need cancellation, the
    /// closure can ignore its `CancellationToken` argument.
    ///
    /// # Example
    ///
    /// ```ignore
    /// my_view.task(|cancel| async move {
    ///     while !cancel.is_cancelled() {
    ///         let tick = ticker.tick().await;
    ///         /* react to tick */
    ///     }
    /// })
    /// ```
    #[inline]
    fn task<F, Fut>(self, factory: F) -> crate::component::data::LifecycleScope<Self>
    where
        F: Fn(tokio_util::sync::CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        crate::component::data::LifecycleScope::new(self).task(factory)
    }

    /// Subscribe to changes on an [`Observable`](crate::state::Observable)
    /// for this view's element lifetime.
    ///
    /// At mount time, the callback is hooked via
    /// [`Observable::subscribe_changes`](crate::state::Observable::subscribe_changes);
    /// at unmount, the returned [`Subscription`](crate::state::Subscription)
    /// is dropped (and the callback is unhooked). Consumers that need initial
    /// state and future changes as one atomic binding must use
    /// [`Observable::subscribe_and_snapshot`](crate::state::Observable::subscribe_and_snapshot).
    /// Mirrors SwiftUI's `.onChange(of:)` for the side-effect case.
    ///
    /// The callback fires synchronously on the writer thread. For
    /// UI-driving reactions, prefer
    /// [`ReactiveContext::read`](crate::reactive::ReactiveContext::read) inside
    /// a [`Reactive`](crate::component::data::Reactive) scope; `.on_change` is
    /// for side effects (auto-save,
    /// derived storage, telemetry) that should not gate the render.
    ///
    /// # Example
    ///
    /// ```ignore
    /// my_view.on_change(&counter, |new_value| {
    ///     persist_to_disk(*new_value);
    /// })
    /// ```
    #[inline]
    fn on_change<T, F>(
        self,
        observable: &crate::state::Observable<T>,
        callback: F,
    ) -> crate::component::data::LifecycleScope<Self>
    where
        T: Clone + Send + Sync + 'static,
        F: Fn(&T) + Send + Sync + 'static,
    {
        crate::component::data::LifecycleScope::new(self).on_change(observable.clone(), callback)
    }

    /// Memoize this view to skip rebuilds when unchanged.
    ///
    /// The view type must implement `PartialEq` to detect changes and `Clone`
    /// to cache the view data for comparison.
    ///
    /// Use this for expensive views that don't change often. The memoized view
    /// will only rebuild when the view data is different from the cached version.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Skip rebuild when chart_id hasn't changed
    /// ExpensiveChart { id: chart_id }.memo()
    ///
    /// // Works with any view that implements PartialEq + Clone
    /// RectView::new().fill(Color::BLUE).memo()
    /// ```
    #[inline]
    fn memo(self) -> Memo<Self>
    where
        Self: PartialEq + Clone,
    {
        Memo::new(self)
    }
}

impl<V: View + Sized> InteractionModifiers for V {}
