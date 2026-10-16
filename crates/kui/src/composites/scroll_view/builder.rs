//! [`ScrollView`] builder and [`View`] implementation.

use std::sync::Arc;

use parking_lot::Mutex;

use crate::animation::AnimationPolicy;
use crate::component::{AnyView, BuildContext, View};
use crate::interaction::ElementId;
use crate::layout::{Rect, Size};

use super::super::scroll_physics::{MomentumState, ScrollPhysics};
use super::activity::ScrollActivity;
use super::config::{
    ScrollDirection, ScrollWheelBehavior, ScrollbarVisibility, scrollbar_rest_opacity,
};
use super::element::ScrollViewElement;
use super::offset::ScrollOffset;
use super::scrollbar::ScrollbarShared;
use super::style::ScrollbarStyle;
use crate::animation::AnimatedField;

/// A scrollable view container.
pub struct ScrollView<V> {
    /// The content view.
    pub(super) content: V,
    /// Scroll direction.
    pub(super) direction: ScrollDirection,
    /// Scrollbar rendering policy.
    pub(super) scrollbar_visibility: ScrollbarVisibility,
    /// Wheel/trackpad axis mapping policy.
    pub(super) wheel_behavior: ScrollWheelBehavior,
    /// Kinetic / momentum scrolling configuration.
    pub(super) physics: ScrollPhysics,
    /// Caller-supplied scrollbar style. Resolves selectively against the
    /// active [`KuiControlTheme`]: fields the caller left at
    /// [`ScrollbarStyle::default()`] inherit from the theme; fields the
    /// caller changed win.
    pub(super) style: ScrollbarStyle,
}

impl<V> ScrollView<V> {
    /// Create a new scroll view with the given content.
    pub fn new(content: V) -> Self {
        Self {
            content,
            direction: ScrollDirection::Vertical,
            scrollbar_visibility: ScrollbarVisibility::Auto,
            wheel_behavior: ScrollWheelBehavior::NativeAxes,
            physics: ScrollPhysics::default(),
            style: ScrollbarStyle::default(),
        }
    }

    /// Set the scroll direction.
    #[must_use]
    pub fn direction(mut self, direction: ScrollDirection) -> Self {
        self.direction = direction;
        self
    }

    /// Set the scrollbar rendering policy.
    #[must_use]
    pub fn scrollbar_visibility(mut self, visibility: ScrollbarVisibility) -> Self {
        self.scrollbar_visibility = visibility;
        self
    }

    /// Set how wheel/trackpad deltas map onto this scroll view.
    #[must_use]
    pub fn wheel_behavior(mut self, behavior: ScrollWheelBehavior) -> Self {
        self.wheel_behavior = behavior;
        self
    }

    /// Override the scroll-physics configuration. Use
    /// [`ScrollPhysics::disabled`] to opt out of kinetic momentum entirely.
    #[must_use]
    pub fn physics(mut self, physics: ScrollPhysics) -> Self {
        self.physics = physics;
        self
    }

    /// Override the scrollbar visual style. Fields left at
    /// [`ScrollbarStyle::default()`] inherit from the active
    /// [`crate::environment::KuiControlTheme`]; fields the caller
    /// changes win over the theme — same selective-override pattern as
    /// `Button::style`.
    #[must_use]
    pub fn scrollbar_style(mut self, style: ScrollbarStyle) -> Self {
        self.style = style;
        self
    }

    /// Create a vertical scroll view.
    pub fn vertical(content: V) -> Self {
        Self::new(content).direction(ScrollDirection::Vertical)
    }

    /// Create a horizontal scroll view.
    pub fn horizontal(content: V) -> Self {
        Self::new(content).direction(ScrollDirection::Horizontal)
    }

    /// Selectively merge the caller's `style` over the theme baseline.
    /// For each field, if the caller's value differs from
    /// [`ScrollbarStyle::default()`] the caller wins; otherwise the
    /// theme value stays. Mirrors `Button::resolve_style`.
    fn resolve_scrollbar_style(
        &self,
        control_theme: Option<&Arc<dyn crate::environment::KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> ScrollbarStyle {
        let mut resolved = control_theme.map_or_else(ScrollbarStyle::default, |theme| {
            theme.scrollbar_with_context(style_context)
        });

        let baseline = ScrollbarStyle::default();
        if self.style.thumb_color != baseline.thumb_color {
            resolved.thumb_color = self.style.thumb_color;
        }
        if self.style.thumb_color_active != baseline.thumb_color_active {
            resolved.thumb_color_active = self.style.thumb_color_active;
        }
        if self.style.track_color != baseline.track_color {
            resolved.track_color = self.style.track_color;
        }
        if self.style.track_color_active != baseline.track_color_active {
            resolved.track_color_active = self.style.track_color_active;
        }
        if self.style.thumb_corner_radii != baseline.thumb_corner_radii {
            resolved.thumb_corner_radii = self.style.thumb_corner_radii;
        }
        if self.style.track_corner_radii != baseline.track_corner_radii {
            resolved.track_corner_radii = self.style.track_corner_radii;
        }
        if (self.style.thickness - baseline.thickness).abs() > f32::EPSILON {
            resolved.thickness = self.style.thickness;
        }
        if (self.style.thickness_expanded - baseline.thickness_expanded).abs() > f32::EPSILON {
            resolved.thickness_expanded = self.style.thickness_expanded;
        }
        if self.style.thumb_inset != baseline.thumb_inset {
            resolved.thumb_inset = self.style.thumb_inset;
        }
        if self.style.thumb_stroke != baseline.thumb_stroke {
            resolved.thumb_stroke = self.style.thumb_stroke;
        }
        if (self.style.min_thumb_length - baseline.min_thumb_length).abs() > f32::EPSILON {
            resolved.min_thumb_length = self.style.min_thumb_length;
        }
        if self.style.track_visible != baseline.track_visible {
            resolved.track_visible = self.style.track_visible;
        }

        resolved
    }
}

impl<V: View> View for ScrollView<V> {
    type Element = ScrollViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let initial_opacity = scrollbar_rest_opacity(self.scrollbar_visibility);
        let style_context = ctx.style_context();
        let style = self.resolve_scrollbar_style(ctx.control_theme(), &style_context);
        let id = ElementId::new();
        let shared = Arc::new(Mutex::new(ScrollbarShared {
            layout_owner_id: Some(id),
            direction: self.direction,
            visibility: self.scrollbar_visibility,
            opacity: initial_opacity,
            style: style.clone(),
            ..ScrollbarShared::default()
        }));
        let content = self.content.build_any(ctx);
        ScrollViewElement {
            id,
            children: vec![content],
            cached_child_bounds: vec![Rect::ZERO],
            vertical_slot: None,
            horizontal_slot: None,
            vertical_scrollbar_id: ElementId::new(),
            horizontal_scrollbar_id: ElementId::new(),
            direction: self.direction,
            scrollbar_visibility: self.scrollbar_visibility,
            wheel_behavior: self.wheel_behavior,
            precise_delta_bank: crate::input::PreciseDeltaBank::default(),
            scroll_offset: ScrollOffset::ZERO,
            render_scroll_offset: ScrollOffset::ZERO,
            content_size: Size::ZERO,
            viewport_size: Size::ZERO,
            last_layout_bounded_width: false,
            last_layout_bounded_height: false,
            momentum: MomentumState::new(self.physics),
            activity: ScrollActivity::Idle,
            scheduler: None,
            momentum_ticker: None,
            last_frame_time: ctx.animation_time(),
            scrollbar_opacity: AnimatedField::new(initial_opacity),
            scrollbar_strip_thickness: AnimatedField::new(style.thickness),
            scrollbar_track_alpha: AnimatedField::new(0.0),
            scrollbar_idle_handle: None,
            current_animation_policy: AnimationPolicy::default(),
            shared,
            mount_ctx: None,
            style,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): scrollbar config is
    /// content-level; the content child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        use crate::reconciler::Reconciler;

        // Reconcile only the content child (slot 0). Scrollbar children
        // are managed by ScrollViewElement directly and aren't part of
        // the View tree.
        let (child_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
            &self.content,
            element.children[0].as_mut(),
            ctx,
        );
        let child_outcome = if type_matched {
            child_outcome
        } else {
            Reconciler::unmount_tree_with_cleanup(
                element.children[0].as_mut(),
                ctx.state_storage(),
                ctx.runtime_context()
                    .expect("ScrollView rebuild requires runtime"),
            );
            element.children[0] = Reconciler::build_settled(&self.content, ctx);
            RebuildOutcome::StructureChanged
        };

        let mut own_changed = false;
        let style_context = ctx.style_context();
        let resolved_style = self.resolve_scrollbar_style(ctx.control_theme(), &style_context);
        if element.style != resolved_style {
            element.style = resolved_style;
            own_changed = true;
        }

        if element.direction != self.direction {
            element.direction = self.direction;
            own_changed = true;
        }
        let _ = ctx;
        if element.scrollbar_visibility != self.scrollbar_visibility {
            element.scrollbar_visibility = self.scrollbar_visibility;
            own_changed = true;
            // Reset opacity to the new rest value when the policy changes.
            element
                .scrollbar_opacity
                .reset_to(scrollbar_rest_opacity(self.scrollbar_visibility));
            element.scrollbar_idle_handle = None;
            let mut shared = element.shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
        }
        element.wheel_behavior = self.wheel_behavior;
        element.momentum.set_physics(self.physics);
        let own = if own_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}
