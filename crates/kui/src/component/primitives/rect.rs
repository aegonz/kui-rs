//! Rectangle view with fill and stroke.

use std::sync::Arc;

use crate::animation::{AnimatedField, AnimationChannel};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, CornerRadii, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::DirtyRegistry;
use crate::render::RenderContext;
use crate::scheduler::SchedulerBinding;
use crate::style::{Color, Paint, Shadow, Stroke};

/// A rectangle view with optional fill, stroke, and corner radius.
///
/// An unpainted `RectView::new()` is invisible, not absent: without a fixed
/// size it fills each bounded axis offered by layout, and its element still
/// participates in pointer hit testing. Wrap decorative geometry or an outer
/// declaration-only provider carrier in `.allows_hit_testing(false)` when it
/// must not occlude interactive content behind it.
///
/// # Example
///
/// ```ignore
/// RectView::new()
///     .fill(Color::BLUE)
///     .corner_radius(8.0)
///     .size(100.0, 50.0)
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct RectView {
    /// Fill paint (None = transparent). Solid colors animate; gradient
    /// fills are static (color animation only applies to Solid paints).
    pub fill: Option<Paint>,
    /// Stroke style (None = no stroke).
    pub stroke: Option<Stroke>,
    /// Corner radii for rounded corners.
    pub corner_radii: CornerRadii,
    /// Fixed size (None = fill available space).
    pub fixed_size: Option<Size>,
    /// Stacked shadows. Outset shadows render behind the rect; inset shadows
    /// render over the fill. CSS box-shadow order.
    pub shadows: Vec<Shadow>,
    /// Backdrop blur radius in CSS pixels (0 = disabled). Emits a
    /// [`BackdropBlurPrimitive`] *before* the fill so the blurred
    /// framebuffer paints under this rect's surface.
    pub backdrop_blur: f32,
}

impl RectView {
    /// Create a new rectangle view with no fill or stroke.
    #[inline]
    pub fn new() -> Self {
        Self {
            fill: None,
            stroke: None,
            corner_radii: CornerRadii::ZERO,
            fixed_size: None,
            shadows: Vec::new(),
            backdrop_blur: 0.0,
        }
    }

    /// Create a filled rectangle (accepts `Color`, `Paint`, or anything
    /// `Into<Paint>`).
    #[inline]
    pub fn filled(paint: impl Into<Paint>) -> Self {
        Self {
            fill: Some(paint.into()),
            stroke: None,
            corner_radii: CornerRadii::ZERO,
            fixed_size: None,
            shadows: Vec::new(),
            backdrop_blur: 0.0,
        }
    }

    /// Create a stroked rectangle.
    #[inline]
    pub fn stroked(stroke: Stroke) -> Self {
        Self {
            fill: None,
            stroke: Some(stroke),
            corner_radii: CornerRadii::ZERO,
            fixed_size: None,
            shadows: Vec::new(),
            backdrop_blur: 0.0,
        }
    }

    /// Set the fill paint.
    #[inline]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Self {
        self.fill = Some(paint.into());
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Set uniform corner radius.
    #[inline]
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radii = CornerRadii::all(radius);
        self
    }

    /// Set per-corner radii.
    #[inline]
    pub fn corner_radii(mut self, radii: CornerRadii) -> Self {
        self.corner_radii = radii;
        self
    }

    /// Set a fixed size.
    #[inline]
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.fixed_size = Some(Size::new(width, height));
        self
    }

    /// Set a fixed size from a Size.
    #[inline]
    pub fn fixed_size(mut self, size: Size) -> Self {
        self.fixed_size = Some(size);
        self
    }

    /// Append a single shadow to this rectangle.
    #[inline]
    pub fn shadow(mut self, shadow: Shadow) -> Self {
        self.shadows.push(shadow);
        self
    }

    /// Replace the shadow stack on this rectangle.
    #[inline]
    pub fn shadows(mut self, shadows: Vec<Shadow>) -> Self {
        self.shadows = shadows;
        self
    }

    /// Apply a CSS-style backdrop blur of the given radius (in logical
    /// pixels). The blur samples the framebuffer behind the rect, blurs
    /// it, and composites the result *underneath* this rect's own fill.
    /// Set radius to `0.0` to disable.
    ///
    /// Prefer [`crate::composites::frosted_surface`] over this setter
    /// when building translucent surfaces. `RectView::backdrop_blur`
    /// pushes responsibility for composing clip + blur + fill onto the
    /// caller, which is fragile (a rect with a rounded corner radius
    /// and blur is what the consumer expects, but the blur primitive
    /// requires the corner radii to be threaded through correctly to
    /// avoid a wedge artifact past each corner). `frosted_surface`
    /// bundles the composition order and is the recommended idiom.
    #[inline]
    pub fn backdrop_blur(mut self, radius: f32) -> Self {
        self.backdrop_blur = radius.max(0.0);
        self
    }
}

impl Default for RectView {
    fn default() -> Self {
        Self::new()
    }
}

impl View for RectView {
    type Element = RectElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        RectElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            fill: self.fill.clone(),
            animated_fill: self
                .fill
                .as_ref()
                .and_then(Paint::as_solid)
                .map(AnimatedField::new),
            stroke: self.stroke,
            animated_stroke_color: self.stroke.map(|stroke| AnimatedField::new(stroke.color)),
            corner_radii: self.corner_radii,
            fixed_size: self.fixed_size,
            shadows: self.shadows.clone(),
            backdrop_blur: self.backdrop_blur,
            scheduler: None,
            dirty_registry: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let changed = element.fill != self.fill
            || element.stroke != self.stroke
            || element.corner_radii != self.corner_radii
            || element.fixed_size != self.fixed_size
            || element.shadows != self.shadows
            || element.backdrop_blur != self.backdrop_blur;

        let tx = ctx.transaction();
        let old_solid = element.fill.as_ref().and_then(Paint::as_solid);
        let new_solid = self.fill.as_ref().and_then(Paint::as_solid);
        update_color_field(
            &mut element.animated_fill,
            old_solid,
            new_solid,
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        update_color_field(
            &mut element.animated_stroke_color,
            element.stroke.map(|stroke| stroke.color),
            self.stroke.map(|stroke| stroke.color),
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        element.fill = self.fill.clone();
        element.stroke = self.stroke;
        element.corner_radii = self.corner_radii;
        element.fixed_size = self.fixed_size;
        element.shadows = self.shadows.clone();
        element.backdrop_blur = self.backdrop_blur;

        // Clear dirty flag after rebuild
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing for [`RectView`].
pub struct RectElement {
    id: ElementId,
    dirty: DirtyFlags,
    fill: Option<Paint>,
    animated_fill: Option<AnimatedField<Color>>,
    stroke: Option<Stroke>,
    animated_stroke_color: Option<AnimatedField<Color>>,
    corner_radii: CornerRadii,
    fixed_size: Option<Size>,
    shadows: Vec<Shadow>,
    backdrop_blur: f32,
    /// Cached at [`Self::on_mount`] so `rebuild` can attach a colour
    /// field's controller when the field's first animated change arrives.
    scheduler: Option<Arc<SchedulerBinding>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
}

impl Element for RectElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let desired = if let Some(size) = self.fixed_size {
            // `fixed_size` means "I want to be this size".
            size
        } else {
            // Fill available space (zero on unbounded axes).
            Size::new(
                if constraints.has_bounded_width() {
                    constraints.max.width
                } else {
                    0.0
                },
                if constraints.has_bounded_height() {
                    constraints.max.height
                } else {
                    0.0
                },
            )
        };
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }

        // Local bounds at origin (0, 0)
        let bounds = Rect::new(Point::ZERO, size);

        // Apply corner radii, clamped to bounds
        let radii = self.corner_radii.clamp_to_size(size);

        // Outset shadows: render *before* the fill so they paint behind.
        for shadow in &self.shadows {
            if shadow.inset || shadow.is_none() {
                continue;
            }
            ctx.draw_shadow(bounds, radii, *shadow);
        }

        // Backdrop blur: emit *between* outset shadows and the fill so the
        // blurred backdrop paints behind the surface but in front of the
        // outset shadows.
        if self.backdrop_blur > 0.0 {
            ctx.draw_backdrop_blur(bounds, radii, self.backdrop_blur);
        }

        // Emit a single Rect primitive carrying fill, stroke, and corner_radii
        // together so the GPU tessellator can render the stroke as a proper
        // rounded ring (not four straight segments around a rounded fill).
        //
        // Exception: a *dashed* stroke can't ride on the Rect primitive — the
        // GPU lowers a rect stroke either to four solid line segments (sharp)
        // or to a single shader-side SDF ring (rounded), neither of which
        // consumes a `DashPattern`. So when the stroke carries a dash we keep
        // the fill on the Rect (stroke cleared) and emit the border separately
        // as dashed edge lines via the render context's dash support.
        let fill = self.render_fill();
        let stroke = self.render_stroke();
        let dashed_stroke = stroke.filter(|s| !s.is_none() && s.dash.is_some());

        if fill.is_some() || (stroke.is_some() && dashed_stroke.is_none()) {
            ctx.draw_rect(
                bounds,
                &crate::render::BoxStyle {
                    fill,
                    // Solid strokes ride on the Rect; dashed strokes are
                    // emitted as separate dashed lines below.
                    stroke: if dashed_stroke.is_some() {
                        None
                    } else {
                        stroke
                    },
                    corner_radii: radii,
                    shadows: Vec::new(),
                },
            );
        }

        if let Some(stroke) = dashed_stroke {
            emit_dashed_border(ctx, bounds, radii, stroke);
        }

        // Inset shadows: render *after* the fill (they paint over it).
        for shadow in &self.shadows {
            if !shadow.inset || shadow.is_none() {
                continue;
            }
            ctx.draw_shadow(bounds, radii, *shadow);
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl RectElement {
    fn render_fill(&self) -> Option<Paint> {
        // Animated path applies only to Solid paints — gradients don't
        // animate today (we'd need per-stop tweens). Solid + animation:
        // read the field's current value. Otherwise: clone the static paint.
        if let Some(field) = self.animated_fill.as_ref() {
            return Some(Paint::Solid(field.value()));
        }
        self.fill.clone()
    }

    fn render_stroke(&self) -> Option<Stroke> {
        self.stroke.map(|stroke| Stroke {
            color: self
                .animated_stroke_color
                .as_ref()
                .map(AnimatedField::value)
                .unwrap_or(stroke.color),
            ..stroke
        })
    }
}

/// Emit a dashed rectangle border as four dashed edge lines.
///
/// The render context's [`DashPattern`](crate::style::DashPattern) support
/// only dashes straight `LinePrimitive`s, so a dashed border is drawn as one
/// dashed line per side.
///
/// **Rounded corners:** the corner arcs are drawn by a shader-side SDF ring
/// that cannot be dashed, so for a rounded dashed border the four straight
/// edges are inset to start/end at the corner tangent points and the arcs are
/// *not* drawn. The result is a dashed border with open (undrawn) corners.
/// Callers that need closed rounded dashed corners should fall back to a solid
/// stroke. A sharp-corner border (all radii zero) dashes cleanly edge-to-edge.
fn emit_dashed_border(ctx: &mut RenderContext, bounds: Rect, radii: CornerRadii, stroke: Stroke) {
    let Some(dash) = stroke.dash else {
        return;
    };
    let left = bounds.left();
    let top = bounds.top();
    let right = bounds.right();
    let bottom = bounds.bottom();

    // Inset each edge by the adjacent corner radii so the straight runs stop
    // at the corner tangent points (zero radii → full-length edges).
    let tl = radii.top_left.max(0.0);
    let tr = radii.top_right.max(0.0);
    let br = radii.bottom_right.max(0.0);
    let bl = radii.bottom_left.max(0.0);

    let edges = [
        // Top edge: left→right, inset by the two top corner radii.
        (Point::new(left + tl, top), Point::new(right - tr, top)),
        // Right edge: top→bottom, inset by the two right corner radii.
        (Point::new(right, top + tr), Point::new(right, bottom - br)),
        // Bottom edge: right→left, inset by the two bottom corner radii.
        (
            Point::new(right - br, bottom),
            Point::new(left + bl, bottom),
        ),
        // Left edge: bottom→top, inset by the two left corner radii.
        (Point::new(left, bottom - bl), Point::new(left, top + tl)),
    ];

    for (start, end) in edges {
        // Skip degenerate edges (e.g. radii so large the straight run
        // collapses) to avoid emitting zero-length lines.
        if start.distance(end) > f32::EPSILON {
            ctx.draw_dashed_line(start, end, stroke, dash);
        }
    }
}

fn update_color_field(
    field: &mut Option<AnimatedField<Color>>,
    old: Option<Color>,
    new: Option<Color>,
    transaction: &crate::animation::Transaction,
    scheduler: Option<&Arc<SchedulerBinding>>,
    registry: Option<&Arc<DirtyRegistry>>,
    id: ElementId,
) {
    match (field.as_mut(), old, new) {
        (Some(field), Some(_), Some(new)) => {
            field.set_target_attaching(
                new,
                transaction.effective_animation(AnimationChannel::Color),
                scheduler,
                registry.map(|registry| (registry, id)),
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        (_, _, Some(new)) => {
            // An element holds its scheduler from its mount to its unmount.
            *field = Some(AnimatedField::new(new).owner_mounted(scheduler.is_some()));
        }
        _ => {
            *field = None;
        }
    }
}

impl Lifecycle for RectElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        // Render-only — color animations don't move geometry.
        if let Some(field) = self.animated_fill.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        if let Some(field) = self.animated_stroke_color.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
        self.dirty_registry = ctx.dirty_registry().cloned();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        if let Some(field) = self.animated_fill.as_mut() {
            field.detach();
        }
        if let Some(field) = self.animated_stroke_color.as_mut() {
            field.detach();
        }
        self.scheduler = None;
        self.dirty_registry = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationSpec, Transaction};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::lifecycle::MountContext;
    use std::time::Duration;

    fn test_element(
        fill: Option<Color>,
        stroke: Option<Stroke>,
        corner_radii: CornerRadii,
        fixed_size: Option<Size>,
    ) -> RectElement {
        test_element_with_shadows(fill, stroke, corner_radii, fixed_size, Vec::new())
    }

    fn test_element_with_shadows(
        fill: Option<Color>,
        stroke: Option<Stroke>,
        corner_radii: CornerRadii,
        fixed_size: Option<Size>,
        shadows: Vec<Shadow>,
    ) -> RectElement {
        RectElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            fill: fill.map(Paint::Solid),
            animated_fill: fill.map(AnimatedField::new),
            stroke,
            animated_stroke_color: stroke.map(|stroke| AnimatedField::new(stroke.color)),
            corner_radii,
            fixed_size,
            shadows,
            backdrop_blur: 0.0,
            scheduler: None,
            dirty_registry: None,
        }
    }

    #[test]
    fn test_rect_view_new() {
        let view = RectView::new();
        assert!(view.fill.is_none());
        assert!(view.stroke.is_none());
        assert_eq!(view.corner_radii, CornerRadii::ZERO);
        assert!(view.fixed_size.is_none());
    }

    #[test]
    fn test_rect_view_filled() {
        let view = RectView::filled(Color::RED);
        assert_eq!(view.fill, Some(Paint::Solid(Color::RED)));
    }

    #[test]
    fn test_rect_view_stroked() {
        let stroke = Stroke::new(Color::WHITE, 2.0);
        let view = RectView::stroked(stroke);
        assert_eq!(view.stroke, Some(stroke));
    }

    #[test]
    fn test_rect_view_builder() {
        let view = RectView::new()
            .fill(Color::BLUE)
            .stroke(Stroke::new(Color::WHITE, 1.0))
            .corner_radius(8.0)
            .size(100.0, 50.0);

        assert_eq!(view.fill, Some(Paint::Solid(Color::BLUE)));
        assert!(view.stroke.is_some());
        assert_eq!(view.corner_radii, CornerRadii::all(8.0));
        assert_eq!(view.fixed_size, Some(Size::new(100.0, 50.0)));
    }

    #[test]
    fn test_rect_view_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = RectView::filled(Color::RED);
        let element = view.build(&mut ctx);
        assert_eq!(element.fill, Some(Paint::Solid(Color::RED)));
    }

    /// A scheduler on a fixed clock, and the instant the clock starts at.
    fn fixed_clock_scheduler() -> (Arc<SchedulerBinding>, std::time::Instant) {
        use crate::animation::{AnimationClock, FakeAnimationClock};

        let t0 = std::time::Instant::now();
        let scheduler = SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        (scheduler, t0)
    }

    fn mount(
        rect: &mut RectElement,
        scheduler: &Arc<SchedulerBinding>,
        registry: &Arc<DirtyRegistry>,
    ) {
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry.clone());
        mount.set_current_element_id(Some(rect.id));
        Lifecycle::on_mount(rect, &mut mount);
    }

    fn fill_field(rect: &RectElement) -> &AnimatedField<Color> {
        rect.animated_fill
            .as_ref()
            .expect("a solid fill has a field")
    }

    fn stroke_field(rect: &RectElement) -> &AnimatedField<Color> {
        rect.animated_stroke_color
            .as_ref()
            .expect("a stroke has a field")
    }

    fn attached_fields(rect: &RectElement) -> usize {
        [&rect.animated_fill, &rect.animated_stroke_color]
            .into_iter()
            .flatten()
            .filter(|field| field.is_attached())
            .count()
    }

    #[tokio::test]
    async fn mounting_and_unmounting_painted_rects_allocates_and_frees_nothing() {
        use crate::alloc_counter::AllocSnapshot;

        const RECTS: usize = 16;
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let lifecycle = ctx.lifecycle_context();
        let mut measured = Vec::new();
        for (painted, view) in [
            ("filled", RectView::filled(Color::RED)),
            (
                "filled and stroked",
                RectView::filled(Color::RED).stroke(Stroke::new(Color::WHITE, 1.0)),
            ),
        ] {
            let mut rects: Vec<_> = (0..RECTS).map(|_| view.build(&mut ctx)).collect();
            let mut mount =
                MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
                    .with_dirty_registry(h.registry.clone());
            let before = AllocSnapshot::current_thread();
            for rect in &mut rects {
                mount.set_current_element_id(Some(rect.id));
                Lifecycle::on_mount(rect, &mut mount);
            }
            let mounted = AllocSnapshot::current_thread().delta_since(before);
            let controllers: usize = rects.iter().map(attached_fields).sum();

            let before = AllocSnapshot::current_thread();
            for rect in &mut rects {
                Lifecycle::on_unmount(rect, &lifecycle);
            }
            let unmounted = AllocSnapshot::current_thread().delta_since(before);
            eprintln!(
                "RectView, {painted}: {} allocations and {} bytes to mount, {} frees to \
                 unmount, {controllers} controllers, for {RECTS} rects",
                mounted.allocs, mounted.alloc_bytes, unmounted.deallocs
            );
            measured.push((painted, mounted, unmounted, controllers));
        }
        for (painted, mounted, unmounted, controllers) in measured {
            assert_eq!(controllers, 0, "{painted}");
            assert_eq!(mounted.allocs, 0, "{painted}");
            assert_eq!((unmounted.allocs, unmounted.deallocs), (0, 0), "{painted}");
        }
        assert_eq!(h.scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn the_first_animated_fill_change_samples_like_an_eagerly_attached_field() {
        use crate::frame::{Activity, Lane};

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut rect = RectView::filled(Color::RED).build(&mut ctx);
        mount(&mut rect, &scheduler, &h.registry);
        assert!(!fill_field(&rect).is_attached());
        let mut eager = AnimatedField::new(Color::RED);
        eager.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let resolved = ctx
            .transaction_ref()
            .effective_animation(AnimationChannel::Color);
        let created = AnimatedField::<Color>::test_controller_creations();
        RectView::filled(Color::BLUE).rebuild(&mut rect, &mut ctx);
        eager.set_target(Color::BLUE, resolved.clone());
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(fill_field(&rect).value(), Color::RED);
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(scheduler.registration_stats().layout, 0);
        for ms in [0, 10, 30, 50] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(fill_field(&rect).value(), eager.value(), "at {ms} ms");
        }
        assert_ne!(fill_field(&rect).value(), Color::RED);
        assert_ne!(fill_field(&rect).value(), Color::BLUE);
        assert!(h.registry.is_paint_only(rect.id));

        // A change in flight continues from the sampled colour.
        RectView::filled(Color::GREEN).rebuild(&mut rect, &mut ctx);
        eager.set_target(Color::GREEN, resolved);
        for ms in [50, 60, 90, 150, 200] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(fill_field(&rect).value(), eager.value(), "at {ms} ms");
        }
        assert_eq!(fill_field(&rect).value(), Color::GREEN);
        assert!(!fill_field(&rect).is_animating());
        assert_eq!(scheduler.registration_stats().firing(), 0);

        // A field that came to rest animates again with the same controller.
        RectView::filled(Color::RED).rebuild(&mut rect, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(scheduler.registration_stats().firing(), 1);
        Lifecycle::on_unmount(&mut rect, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_fill_change_without_an_animation_builds_no_controller() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, _t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut rect = RectView::filled(Color::RED).build(&mut ctx);
        mount(&mut rect, &scheduler, &h.registry);

        let created = AnimatedField::<Color>::test_controller_creations();
        assert!(RectView::filled(Color::BLUE).rebuild(&mut rect, &mut ctx));
        assert_eq!(fill_field(&rect).value(), Color::BLUE);
        assert_eq!(attached_fields(&rect), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);

        // Nor does an animated rebuild that leaves the colour alone.
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        assert!(!RectView::filled(Color::BLUE).rebuild(&mut rect, &mut ctx));
        assert_eq!(attached_fields(&rect), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_fill_that_appears_on_a_rebuild_is_settled_until_its_next_animated_change() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut rect = RectView::new().build(&mut ctx);
        mount(&mut rect, &scheduler, &h.registry);
        assert!(rect.animated_fill.is_none());

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let created = AnimatedField::<Color>::test_controller_creations();
        RectView::filled(Color::RED).rebuild(&mut rect, &mut ctx);
        assert_eq!(fill_field(&rect).value(), Color::RED);
        assert_eq!(attached_fields(&rect), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);

        RectView::filled(Color::BLUE).rebuild(&mut rect, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(fill_field(&rect).value(), Color::RED);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        assert_ne!(fill_field(&rect).value(), Color::RED);
        assert_ne!(fill_field(&rect).value(), Color::BLUE);
        assert!(h.registry.is_paint_only(rect.id));
        Lifecycle::on_unmount(&mut rect, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    // A fill that appears while the rect is on screen is on screen with it,
    // at its colour. A later animated change that nothing can run lands at
    // once: held for a replay, it would restart from a colour the screen has
    // already left.
    #[tokio::test]
    async fn a_fill_that_appears_on_a_mounted_rect_holds_no_replay() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, _t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut rect = RectView::new().build(&mut ctx);
        mount(&mut rect, &scheduler, &h.registry);
        RectView::filled(Color::RED).rebuild(&mut rect, &mut ctx);

        rect.scheduler = None;
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        RectView::filled(Color::BLUE).rebuild(&mut rect, &mut ctx);
        assert_eq!(fill_field(&rect).value(), Color::BLUE);
        assert!(!fill_field(&rect).is_animating());
    }

    #[tokio::test]
    async fn a_fill_and_a_stroke_animated_before_mount_replay_at_mount() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let view = |colour| RectView::filled(colour).stroke(Stroke::new(colour, 1.0));
        let mut rect = view(Color::RED).build(&mut ctx);
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        view(Color::BLUE).rebuild(&mut rect, &mut ctx);
        assert_eq!(attached_fields(&rect), 0);
        assert!(fill_field(&rect).is_animating());
        assert!(stroke_field(&rect).is_animating());

        mount(&mut rect, &scheduler, &h.registry);
        assert_eq!(attached_fields(&rect), 2);
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(fill_field(&rect).value(), Color::RED);
        assert_eq!(stroke_field(&rect).value(), Color::RED);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        for field in [fill_field(&rect), stroke_field(&rect)] {
            assert_ne!(field.value(), Color::RED);
            assert_ne!(field.value(), Color::BLUE);
        }
        assert!(h.registry.is_paint_only(rect.id));
        scheduler.fire_at(t0 + Duration::from_millis(100));
        assert_eq!(fill_field(&rect).value(), Color::BLUE);
        assert_eq!(stroke_field(&rect).value(), Color::BLUE);
        Lifecycle::on_unmount(&mut rect, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn test_rect_view_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = RectView::filled(Color::RED);
        let mut element = view1.build(&mut ctx);

        let view2 = RectView::filled(Color::BLUE);
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.fill, Some(Paint::Solid(Color::BLUE)));
    }

    #[test]
    fn test_rect_view_rebuild_no_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = RectView::filled(Color::RED);
        let mut element = view.build(&mut ctx);
        let changed = view.rebuild(&mut element, &mut ctx);

        assert!(!changed);
    }

    #[test]
    fn test_rect_element_layout_fixed() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = test_element(
            Some(Color::RED),
            None,
            CornerRadii::ZERO,
            Some(Size::new(100.0, 50.0)),
        );

        let size = element.layout(BoxConstraints::loose(Size::new(200.0, 200.0)), &mut ctx);
        assert_eq!(size, Size::new(100.0, 50.0));
    }

    #[test]
    fn test_rect_element_layout_fill() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = test_element(Some(Color::RED), None, CornerRadii::ZERO, None);

        let size = element.layout(BoxConstraints::tight(Size::new(200.0, 100.0)), &mut ctx);
        assert_eq!(size, Size::new(200.0, 100.0));
    }

    #[test]
    fn test_rect_element_render() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, CornerRadii::ZERO, None);

        element.render(&mut render_ctx, Size::new(100.0, 50.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_rect_element_render_empty_bounds() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, CornerRadii::ZERO, None);

        element.render(&mut render_ctx, Size::ZERO);
        assert!(render_ctx.is_empty());
    }

    #[test]
    fn test_rect_element_render_rounded() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, CornerRadii::all(8.0), None);

        element.render(&mut render_ctx, Size::new(100.0, 50.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_rect_element_has_element_id() {
        let element = test_element(None, None, CornerRadii::ZERO, None);
        let _ = element.element_id();
    }

    #[test]
    fn test_rect_element_dirty_flags() {
        let mut element = test_element(None, None, CornerRadii::ZERO, None);

        // Initially dirty
        assert!(element.dirty_flags().rebuild_needed());

        // Can clear
        element.dirty_flags_mut().unwrap().clear_rebuild();
        assert!(!element.dirty_flags().rebuild_needed());
    }

    #[test]
    fn rect_view_default_has_no_shadows() {
        assert!(RectView::new().shadows.is_empty());
    }

    #[test]
    fn rect_view_shadow_appends_to_stack() {
        let view = RectView::new()
            .shadow(Shadow::ring(2.0, Color::BLACK))
            .shadow(Shadow::new(0.0, 4.0, 8.0, Color::BLACK));
        assert_eq!(view.shadows.len(), 2);
        assert_eq!(view.shadows[0].spread_radius, 2.0);
        assert_eq!(view.shadows[1].offset_y, 4.0);
    }

    #[test]
    fn rect_view_shadows_replaces_stack() {
        let view = RectView::new()
            .shadow(Shadow::ring(2.0, Color::BLACK))
            .shadows(vec![Shadow::ring(4.0, Color::WHITE)]);
        assert_eq!(view.shadows.len(), 1);
        assert_eq!(view.shadows[0].spread_radius, 4.0);
        assert_eq!(view.shadows[0].color, Color::WHITE);
    }

    #[test]
    fn rect_element_emits_outset_shadow_before_fill() {
        let mut render_ctx = RenderContext::new();
        let element = test_element_with_shadows(
            Some(Color::RED),
            None,
            CornerRadii::ZERO,
            None,
            vec![Shadow::ring(4.0, Color::BLACK)],
        );
        element.render(&mut render_ctx, Size::new(20.0, 20.0));

        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 2);
        assert!(matches!(primitives[0], crate::render::Primitive::Shadow(_)));
        assert!(matches!(primitives[1], crate::render::Primitive::Rect(_)));
    }

    #[test]
    fn rect_element_blurred_outset_shadow_routed_through_blur_group() {
        let mut render_ctx = RenderContext::new();
        let element = test_element_with_shadows(
            Some(Color::RED),
            None,
            CornerRadii::ZERO,
            None,
            vec![Shadow::drop(0.0, 4.0, 8.0, Color::BLACK)],
        );
        element.render(&mut render_ctx, Size::new(20.0, 20.0));

        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 2);
        // Blurred outset shadow → blur group with one rect inside.
        let crate::render::Primitive::Group(group) = &primitives[0] else {
            panic!("expected blur group as the outset blurred shadow");
        };
        assert!(matches!(
            group.effect,
            Some(crate::render::GroupEffect::Blur(_))
        ));
        assert_eq!(group.primitives.len(), 1);
        assert!(matches!(primitives[1], crate::render::Primitive::Rect(_)));
    }

    #[test]
    fn rect_element_emits_inset_shadow_after_fill() {
        let mut render_ctx = RenderContext::new();
        let element = test_element_with_shadows(
            Some(Color::RED),
            None,
            CornerRadii::ZERO,
            None,
            vec![Shadow::inset(0.0, 1.0, 0.0, Color::WHITE).with_spread(1.0)],
        );
        element.render(&mut render_ctx, Size::new(20.0, 20.0));

        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 2);
        assert!(matches!(primitives[0], crate::render::Primitive::Rect(_)));
        assert!(matches!(primitives[1], crate::render::Primitive::Shadow(_)));
    }

    #[test]
    fn rect_element_skips_invisible_shadows() {
        let mut render_ctx = RenderContext::new();
        let element = test_element_with_shadows(
            Some(Color::RED),
            None,
            CornerRadii::ZERO,
            None,
            vec![Shadow::NONE, Shadow::ring(2.0, Color::TRANSPARENT)],
        );
        element.render(&mut render_ctx, Size::new(20.0, 20.0));

        // Only the rect should be present.
        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 1);
        assert!(matches!(primitives[0], crate::render::Primitive::Rect(_)));
    }

    #[test]
    fn solid_border_emits_single_rect_primitive_without_dash() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(
            None,
            Some(Stroke::new(Color::WHITE, 2.0)),
            CornerRadii::ZERO,
            None,
        );
        element.render(&mut render_ctx, Size::new(100.0, 50.0));

        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 1);
        let crate::render::Primitive::Rect(rect) = &primitives[0] else {
            panic!("solid border should emit a single Rect primitive");
        };
        assert!(rect.stroke.is_some());
    }

    #[test]
    fn dashed_sharp_border_emits_dashed_line_primitives() {
        use crate::style::DashPattern;
        let mut render_ctx = RenderContext::new();
        let stroke = Stroke::new(Color::WHITE, 2.0).with_dash(Some(DashPattern::new(4.0, 3.0)));
        let element = test_element(None, Some(stroke), CornerRadii::ZERO, None);
        element.render(&mut render_ctx, Size::new(100.0, 50.0));

        // A dashed sharp-corner border lowers to four dashed edge lines —
        // one per side — instead of a Rect SDF stroke.
        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 4, "expected one dashed line per edge");
        for prim in primitives {
            let crate::render::Primitive::Line(line) = prim else {
                panic!("dashed border edges should be Line primitives");
            };
            let dash = line
                .dash
                .expect("each border edge carries the dash pattern");
            assert_eq!(dash.dash, 4.0);
            assert_eq!(dash.gap, 3.0);
        }
    }

    #[test]
    fn dashed_border_with_fill_emits_fill_rect_plus_dashed_edges() {
        use crate::style::DashPattern;
        let mut render_ctx = RenderContext::new();
        let stroke = Stroke::new(Color::WHITE, 2.0).with_dash(Some(DashPattern::new(4.0, 4.0)));
        let element = test_element(Some(Color::RED), Some(stroke), CornerRadii::ZERO, None);
        element.render(&mut render_ctx, Size::new(100.0, 50.0));

        // Fill stays on the Rect primitive (no stroke); the dashed border is
        // emitted separately as four dashed edge lines.
        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 5);
        let crate::render::Primitive::Rect(rect) = &primitives[0] else {
            panic!("fill should be the first primitive (a Rect)");
        };
        assert!(rect.fill.is_some());
        assert!(
            rect.stroke.is_none(),
            "stroke must not ride on the fill Rect when dashed"
        );
        for prim in &primitives[1..] {
            let crate::render::Primitive::Line(line) = prim else {
                panic!("border edges should be Line primitives");
            };
            assert!(line.dash.is_some());
        }
    }

    #[test]
    fn dashed_rounded_border_dashes_straight_edges() {
        use crate::style::DashPattern;
        let mut render_ctx = RenderContext::new();
        let stroke = Stroke::new(Color::WHITE, 2.0).with_dash(Some(DashPattern::new(4.0, 4.0)));
        let element = test_element(None, Some(stroke), CornerRadii::all(5.0), None);
        element.render(&mut render_ctx, Size::new(100.0, 50.0));

        // Rounded + dashed: the four straight edges (inset between corner
        // tangent points) are dashed lines. The corner arcs cannot be dashed
        // (SDF ring), so they are simply not drawn — documented behavior.
        let primitives = render_ctx.primitives();
        assert_eq!(primitives.len(), 4);
        for prim in primitives {
            let crate::render::Primitive::Line(line) = prim else {
                panic!("dashed rounded border edges should be Line primitives");
            };
            assert!(line.dash.is_some());
        }
    }

    #[test]
    fn rect_view_dashed_border_builder_threads_dash() {
        use crate::style::DashPattern;
        let view = RectView::new()
            .stroke(Stroke::new(Color::WHITE, 1.0).with_dash(Some(DashPattern::new(2.0, 2.0))));
        assert!(view.stroke.expect("stroke").dash.is_some());
    }

    #[test]
    fn rect_view_rebuild_detects_shadow_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view1 = RectView::filled(Color::RED);
        let mut element = view1.build(&mut ctx);
        let view2 = RectView::filled(Color::RED).shadow(Shadow::ring(2.0, Color::BLACK));
        let changed = view2.rebuild(&mut element, &mut ctx);
        assert!(changed);
        assert_eq!(element.shadows.len(), 1);
    }
}
