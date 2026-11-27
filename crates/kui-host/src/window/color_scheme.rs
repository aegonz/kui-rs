//! The operating system's appearance and motion/power preferences (`F-219`),
//! as the host reports them to a window.

/// Resolved operating-system color scheme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SystemColorScheme {
    /// Light system appearance.
    Light,
    /// Dark system appearance.
    #[default]
    Dark,
}

impl From<winit::window::Theme> for SystemColorScheme {
    /// The scheme of winit's `ThemeChanged`, for the host's
    /// `WindowEvent::ThemeChanged`.
    fn from(theme: winit::window::Theme) -> Self {
        match theme {
            winit::window::Theme::Light => Self::Light,
            winit::window::Theme::Dark => Self::Dark,
        }
    }
}

/// Host appearance and motion/power accessibility preferences (`F-219`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SystemAppearance {
    /// Current operating-system light/dark colour scheme.
    pub color_scheme: SystemColorScheme,
    /// Whether the operating system's "Reduce Motion" preference is enabled.
    pub reduce_motion: bool,
    /// Whether the operating system's Low Power Mode is enabled.
    pub low_power: bool,
}

impl SystemAppearance {
    /// Query the OS appearance and accessibility/power preferences for
    /// `window` on the main thread.
    #[must_use]
    pub fn for_window(window: &winit::window::Window) -> Self {
        Self {
            color_scheme: window_color_scheme(window),
            reduce_motion: system_reduce_motion(),
            low_power: system_low_power(),
        }
    }
}

/// Read `window`'s current OS light/dark theme, defaulting to
/// [`SystemColorScheme::Dark`] when unavailable.
#[must_use]
fn window_color_scheme(window: &winit::window::Window) -> SystemColorScheme {
    window
        .theme()
        .map(SystemColorScheme::from)
        .unwrap_or_default()
}

/// Read whether the OS "Reduce Motion" accessibility preference is enabled.
///
/// Main-thread safe and headless safe on macOS (`NSWorkspace`); returns
/// `false` on unsupported platforms.
#[must_use]
pub fn system_reduce_motion() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_app_kit_03::NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Read whether the OS Low Power Mode is currently enabled.
///
/// Thread-safe and headless safe on macOS (`NSProcessInfo`); returns `false`
/// on unsupported platforms.
#[must_use]
pub fn system_low_power() -> bool {
    #[cfg(target_os = "macos")]
    {
        objc2_foundation_03::NSProcessInfo::processInfo().isLowPowerModeEnabled()
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Observes process-wide OS motion and power preference changes (`F-219`).
///
/// Invokes the registered callback on the main queue whenever macOS posts
/// `NSProcessInfoPowerStateDidChangeNotification` or
/// `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`.
///
/// Dropping this handle unregisters both observers from their respective
/// notification centers.
#[derive(Debug)]
pub struct SystemPreferencesObserver {
    #[cfg(target_os = "macos")]
    power_observer: objc2_06::rc::Retained<
        objc2_06::runtime::ProtocolObject<dyn objc2_06::runtime::NSObjectProtocol>,
    >,
    #[cfg(target_os = "macos")]
    workspace_observer: objc2_06::rc::Retained<
        objc2_06::runtime::ProtocolObject<dyn objc2_06::runtime::NSObjectProtocol>,
    >,
}

impl SystemPreferencesObserver {
    /// Start observing OS Reduce Motion and Low Power Mode changes, calling
    /// `on_change` on the main queue on each notification.
    ///
    /// Returns `None` off macOS.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        use std::ptr::NonNull;
        use std::sync::Arc;

        use block2_06::RcBlock;
        use objc2_app_kit_03::{
            NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification,
        };
        use objc2_foundation_03::{
            NSNotification, NSNotificationCenter, NSOperationQueue,
            NSProcessInfoPowerStateDidChangeNotification,
        };

        let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(on_change);
        let queue = NSOperationQueue::mainQueue();

        let power_cb = Arc::clone(&on_change);
        let power_block = RcBlock::new(move |_: NonNull<NSNotification>| power_cb());
        let default_center = NSNotificationCenter::defaultCenter();
        // SAFETY: `NSProcessInfoPowerStateDidChangeNotification` is an
        // immutable Foundation static; the block runs on the main queue,
        // captures only a `Send + Sync` `Arc`, and the center copies it.
        let power_observer = unsafe {
            default_center.addObserverForName_object_queue_usingBlock(
                Some(NSProcessInfoPowerStateDidChangeNotification),
                None,
                Some(&queue),
                &power_block,
            )
        };

        let workspace_cb = on_change;
        let workspace_block = RcBlock::new(move |_: NonNull<NSNotification>| workspace_cb());
        let workspace_center = NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`
        // is an immutable AppKit static posted on `NSWorkspace`'s notification
        // center; the block runs on the main queue, captures only a
        // `Send + Sync` `Arc`, and the center copies it.
        let workspace_observer = unsafe {
            workspace_center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification),
                None,
                Some(&queue),
                &workspace_block,
            )
        };

        Some(Self {
            power_observer,
            workspace_observer,
        })
    }

    /// Start observing OS Reduce Motion and Low Power Mode changes.
    ///
    /// Returns `None` off macOS.
    #[cfg(not(target_os = "macos"))]
    #[must_use]
    pub fn new(on_change: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let _ = on_change;
        None
    }
}

#[cfg(target_os = "macos")]
impl Drop for SystemPreferencesObserver {
    fn drop(&mut self) {
        let default_center = objc2_foundation_03::NSNotificationCenter::defaultCenter();
        // SAFETY: `power_observer` is a token returned by `default_center`.
        unsafe { default_center.removeObserver(self.power_observer.as_ref()) };

        let workspace_center =
            objc2_app_kit_03::NSWorkspace::sharedWorkspace().notificationCenter();
        // SAFETY: `workspace_observer` is a token returned by `workspace_center`.
        unsafe { workspace_center.removeObserver(self.workspace_observer.as_ref()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn winit_themes_map_to_their_schemes() {
        assert_eq!(
            SystemColorScheme::from(winit::window::Theme::Light),
            SystemColorScheme::Light
        );
        assert_eq!(
            SystemColorScheme::from(winit::window::Theme::Dark),
            SystemColorScheme::Dark
        );
    }

    /// The queries answer and the observer registers and drops cleanly
    /// with no window. Nothing here posts a notification, so its callback
    /// is not run headless.
    #[test]
    fn system_preference_queries_and_observer_are_headless_safe() {
        let _ = system_reduce_motion();
        let _ = system_low_power();
        let observer = SystemPreferencesObserver::new(|| {});
        #[cfg(target_os = "macos")]
        assert!(observer.is_some());
        drop(observer);
    }
}
