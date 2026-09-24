//! Typed responsive metrics, conditions, and style values.
//!
//! KUI keeps responsive behavior Rust-native: callers compose typed
//! conditions and values rather than feeding CSS strings into a selector
//! cascade. Conditions resolve against the nearest query container first,
//! with explicit viewport conditions available when the window is the
//! intended axis of adaptation.

use crate::environment::{ControlSize, Density, Environment};
use crate::layout::{EdgeInsets, Size, SizeClass};

/// Metrics for the current root viewport.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportMetrics {
    /// Logical window size in points.
    pub logical_size: Size,
    /// Physical scale factor for the window.
    pub scale_factor: f32,
    /// Horizontal size class derived from the logical viewport width.
    pub size_class: SizeClass,
}

impl ViewportMetrics {
    /// Build viewport metrics for a logical window size.
    #[inline]
    pub fn new(logical_size: Size, scale_factor: f32) -> Self {
        Self {
            logical_size,
            scale_factor,
            size_class: SizeClass::from_width(logical_size.width),
        }
    }
}

impl Default for ViewportMetrics {
    #[inline]
    fn default() -> Self {
        Self::new(Size::ZERO, 1.0)
    }
}

/// Metrics for the nearest responsive query container.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ContainerMetrics {
    /// Logical container size in points.
    pub size: Size,
    /// Inline axis size. KUI currently uses horizontal writing mode, so this
    /// is the same as `size.width`.
    pub inline_size: f32,
    /// Block axis size. KUI currently uses horizontal writing mode, so this is
    /// the same as `size.height`.
    pub block_size: f32,
    /// Horizontal size class derived from the container inline size.
    pub size_class: SizeClass,
}

impl ContainerMetrics {
    /// Build container metrics for a logical container size.
    #[inline]
    pub fn new(size: Size) -> Self {
        Self {
            size,
            inline_size: size.width,
            block_size: size.height,
            size_class: SizeClass::from_width(size.width),
        }
    }
}

impl Default for ContainerMetrics {
    #[inline]
    fn default() -> Self {
        Self::new(Size::ZERO)
    }
}

/// Style resolution context supplied to framework and app-owned control styles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StyleContext {
    /// Root viewport metrics.
    pub viewport: ViewportMetrics,
    /// Nearest responsive query container metrics.
    pub container: ContainerMetrics,
    /// Effective control sizing rung after applying density. Themes use this
    /// to pick rung-appropriate font/padding/min/corner.
    pub control_size: ControlSize,
}

impl StyleContext {
    /// Create a style context from viewport and container metrics. Uses the
    /// default `ControlSize::Regular` for the control sizing rung.
    #[inline]
    pub const fn new(viewport: ViewportMetrics, container: ContainerMetrics) -> Self {
        Self {
            viewport,
            container,
            control_size: ControlSize::Regular,
        }
    }

    /// Resolve the current style context from an environment.
    ///
    /// Reads `ControlSize` and `Density` from the environment (defaulting
    /// to `Regular` / `Standard` when absent) and stores the density-shifted
    /// rung in `control_size`.
    #[inline]
    pub fn from_environment(env: &Environment) -> Self {
        let viewport = env.get::<ViewportMetrics>().copied().unwrap_or_default();
        let container = env
            .get::<ContainerMetrics>()
            .copied()
            .unwrap_or_else(|| ContainerMetrics::new(viewport.logical_size));
        let requested = env.get::<ControlSize>().copied().unwrap_or_default();
        let density = env.get::<Density>().copied().unwrap_or_default();
        Self {
            viewport,
            container,
            control_size: density.apply(requested),
        }
    }
}

impl Default for StyleContext {
    #[inline]
    fn default() -> Self {
        Self {
            viewport: ViewportMetrics::default(),
            container: ContainerMetrics::default(),
            control_size: ControlSize::Regular,
        }
    }
}

/// A typed responsive condition.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ResponsiveCondition {
    /// Always matches.
    Always,
    /// Match against nearest container inline size.
    ContainerMinWidth(f32),
    /// Match against nearest container inline size.
    ContainerMaxWidth(f32),
    /// Match against nearest container block size.
    ContainerMinHeight(f32),
    /// Match against nearest container block size.
    ContainerMaxHeight(f32),
    /// Match against nearest container size class.
    ContainerSizeClassAtLeast(SizeClass),
    /// Match against root viewport width.
    ViewportMinWidth(f32),
    /// Match against root viewport width.
    ViewportMaxWidth(f32),
    /// Match against root viewport height.
    ViewportMinHeight(f32),
    /// Match against root viewport height.
    ViewportMaxHeight(f32),
    /// Match against root viewport size class.
    ViewportSizeClassAtLeast(SizeClass),
    /// Match when the nearest container's inline size is at least the
    /// breakpoint's threshold.
    ContainerBreakpointAtLeast(crate::layout::Breakpoint),
    /// Match when the root viewport's width is at least the breakpoint's
    /// threshold.
    ViewportBreakpointAtLeast(crate::layout::Breakpoint),
}

impl ResponsiveCondition {
    /// Return whether the condition matches the style context.
    #[inline]
    pub fn matches(self, ctx: &StyleContext) -> bool {
        match self {
            Self::Always => true,
            Self::ContainerMinWidth(width) => ctx.container.inline_size >= width,
            Self::ContainerMaxWidth(width) => ctx.container.inline_size < width,
            Self::ContainerMinHeight(height) => ctx.container.block_size >= height,
            Self::ContainerMaxHeight(height) => ctx.container.block_size < height,
            Self::ContainerSizeClassAtLeast(size_class) => {
                ctx.container.size_class.at_least(size_class)
            }
            Self::ViewportMinWidth(width) => ctx.viewport.logical_size.width >= width,
            Self::ViewportMaxWidth(width) => ctx.viewport.logical_size.width < width,
            Self::ViewportMinHeight(height) => ctx.viewport.logical_size.height >= height,
            Self::ViewportMaxHeight(height) => ctx.viewport.logical_size.height < height,
            Self::ViewportSizeClassAtLeast(size_class) => {
                ctx.viewport.size_class.at_least(size_class)
            }
            Self::ContainerBreakpointAtLeast(bp) => bp.matches(ctx.container.inline_size),
            Self::ViewportBreakpointAtLeast(bp) => bp.matches(ctx.viewport.logical_size.width),
        }
    }
}

/// A value with condition-specific overrides.
#[derive(Clone, Debug, PartialEq)]
pub struct Responsive<T> {
    base: T,
    overrides: Vec<(ResponsiveCondition, T)>,
}

impl<T> Responsive<T> {
    /// Create a responsive value with a base fallback.
    #[inline]
    pub fn new(base: T) -> Self {
        Self {
            base,
            overrides: Vec::new(),
        }
    }

    /// Add an override. Later matching overrides win.
    #[inline]
    #[must_use]
    pub fn when(mut self, condition: ResponsiveCondition, value: T) -> Self {
        self.overrides.push((condition, value));
        self
    }

    /// Add an override that takes effect when the containing element's
    /// inline size is at least the breakpoint's threshold.
    #[inline]
    #[must_use]
    pub fn at_breakpoint(self, breakpoint: crate::layout::Breakpoint, value: T) -> Self {
        self.when(
            ResponsiveCondition::ContainerBreakpointAtLeast(breakpoint),
            value,
        )
    }

    /// Add an override that takes effect when the root viewport's width
    /// is at least the breakpoint's threshold.
    #[inline]
    #[must_use]
    pub fn at_viewport_breakpoint(self, breakpoint: crate::layout::Breakpoint, value: T) -> Self {
        self.when(
            ResponsiveCondition::ViewportBreakpointAtLeast(breakpoint),
            value,
        )
    }

    /// Resolve the value for a style context.
    #[inline]
    pub fn resolve(&self, ctx: &StyleContext) -> &T {
        self.overrides
            .iter()
            .rev()
            .find_map(|(condition, value)| condition.matches(ctx).then_some(value))
            .unwrap_or(&self.base)
    }
}

impl<T> From<T> for Responsive<T> {
    #[inline]
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

/// Responsive frame values used by the `responsive_frame` modifier.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ResponsiveFrameSpec {
    /// Responsive width.
    pub width: Option<Responsive<crate::layout::Length>>,
    /// Responsive height.
    pub height: Option<Responsive<crate::layout::Length>>,
    /// Responsive minimum width.
    pub min_width: Option<Responsive<f32>>,
    /// Responsive maximum width.
    pub max_width: Option<Responsive<f32>>,
    /// Responsive minimum height.
    pub min_height: Option<Responsive<f32>>,
    /// Responsive maximum height.
    pub max_height: Option<Responsive<f32>>,
}

impl ResponsiveFrameSpec {
    /// Set responsive width.
    #[inline]
    #[must_use]
    pub fn width(mut self, width: impl Into<Responsive<crate::layout::Length>>) -> Self {
        self.width = Some(width.into());
        self
    }

    /// Set responsive height.
    #[inline]
    #[must_use]
    pub fn height(mut self, height: impl Into<Responsive<crate::layout::Length>>) -> Self {
        self.height = Some(height.into());
        self
    }

    /// Set responsive minimum width.
    #[inline]
    #[must_use]
    pub fn min_width(mut self, min_width: impl Into<Responsive<f32>>) -> Self {
        self.min_width = Some(min_width.into());
        self
    }

    /// Set responsive maximum width.
    #[inline]
    #[must_use]
    pub fn max_width(mut self, max_width: impl Into<Responsive<f32>>) -> Self {
        self.max_width = Some(max_width.into());
        self
    }
}

/// Install root viewport metrics into an environment.
#[inline]
pub fn install_root_metrics(env: &mut Environment, logical_size: Size, scale_factor: f32) {
    let viewport = ViewportMetrics::new(logical_size, scale_factor);
    let container = ContainerMetrics::new(logical_size);
    env.insert(viewport);
    env.insert(container);
    env.insert(StyleContext::new(viewport, container));
}

/// Create a child environment whose nearest query container has `size`.
pub fn environment_for_container(parent: &Environment, size: Size) -> Environment {
    let mut env = parent.child();
    let viewport = parent.get::<ViewportMetrics>().copied().unwrap_or_default();
    let container = ContainerMetrics::new(size);
    env.insert(container);
    env.insert(StyleContext::new(viewport, container));
    env
}

/// Resolve a responsive edge inset value from an environment.
#[inline]
pub fn resolve_edge_insets(value: &Responsive<EdgeInsets>, env: &Environment) -> EdgeInsets {
    *value.resolve(&StyleContext::from_environment(env))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Length;

    #[test]
    fn responsive_conditions_prefer_container_by_default() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1200.0, 800.0), 2.0),
            ContainerMetrics::new(Size::new(320.0, 44.0)),
        );

        assert!(ResponsiveCondition::ContainerMinWidth(300.0).matches(&ctx));
        assert!(!ResponsiveCondition::ContainerMinWidth(840.0).matches(&ctx));
        assert!(ResponsiveCondition::ViewportMinWidth(840.0).matches(&ctx));
    }

    #[test]
    fn responsive_value_uses_last_matching_override() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1024.0, 768.0), 1.0),
            ContainerMetrics::new(Size::new(900.0, 44.0)),
        );
        let value = Responsive::new(Length::Px(10.0))
            .when(
                ResponsiveCondition::ContainerMinWidth(600.0),
                Length::Px(20.0),
            )
            .when(
                ResponsiveCondition::ContainerMinWidth(840.0),
                Length::Px(30.0),
            );

        assert_eq!(*value.resolve(&ctx), Length::Px(30.0));
    }

    #[test]
    fn container_breakpoint_at_least_matches_threshold() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1024.0, 768.0), 1.0),
            ContainerMetrics::new(Size::new(800.0, 44.0)),
        );
        // Container is 800px wide → MD (768) and below match; LG (992) doesn't.
        assert!(
            ResponsiveCondition::ContainerBreakpointAtLeast(crate::layout::Breakpoint::MD)
                .matches(&ctx)
        );
        assert!(
            !ResponsiveCondition::ContainerBreakpointAtLeast(crate::layout::Breakpoint::LG)
                .matches(&ctx)
        );
    }

    #[test]
    fn viewport_breakpoint_at_least_matches_threshold() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1300.0, 800.0), 1.0),
            ContainerMetrics::new(Size::new(400.0, 44.0)),
        );
        // Viewport is 1300 → XL (1200) matches; XXL (1400) doesn't.
        assert!(
            ResponsiveCondition::ViewportBreakpointAtLeast(crate::layout::Breakpoint::XL)
                .matches(&ctx)
        );
        assert!(
            !ResponsiveCondition::ViewportBreakpointAtLeast(crate::layout::Breakpoint::XXL)
                .matches(&ctx)
        );
    }

    #[test]
    fn responsive_at_breakpoint_chains_through_to_container() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1500.0, 800.0), 1.0),
            ContainerMetrics::new(Size::new(900.0, 44.0)),
        );
        // Container is 900px → matches SM, MD; not LG.
        let value = Responsive::new(Length::Px(8.0))
            .at_breakpoint(crate::layout::Breakpoint::MD, Length::Px(16.0))
            .at_breakpoint(crate::layout::Breakpoint::LG, Length::Px(24.0));
        assert_eq!(*value.resolve(&ctx), Length::Px(16.0));
    }

    #[test]
    fn responsive_at_viewport_breakpoint_uses_viewport_width() {
        let ctx = StyleContext::new(
            ViewportMetrics::new(Size::new(1500.0, 800.0), 1.0),
            ContainerMetrics::new(Size::new(100.0, 44.0)),
        );
        // Container is tiny but viewport is XXL (1400+).
        let value = Responsive::new(Length::Px(8.0))
            .at_viewport_breakpoint(crate::layout::Breakpoint::XXL, Length::Px(48.0));
        assert_eq!(*value.resolve(&ctx), Length::Px(48.0));
    }

    #[test]
    fn root_metrics_install_viewport_and_container_fallback() {
        let mut env = Environment::new();
        install_root_metrics(&mut env, Size::new(640.0, 480.0), 2.0);

        let ctx = StyleContext::from_environment(&env);
        assert_eq!(ctx.viewport.logical_size, Size::new(640.0, 480.0));
        assert_eq!(ctx.viewport.scale_factor, 2.0);
        assert_eq!(ctx.container.size, Size::new(640.0, 480.0));
    }
}
