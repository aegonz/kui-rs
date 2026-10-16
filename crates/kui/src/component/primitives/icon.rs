//! Native symbol view for UI chrome icons.

use std::sync::Arc;
use std::time::Duration;

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::animation::{
    AnimatedField, AnimationChannel, AnimationSpec, Curve, ResolvedAnimationSpec, Transaction,
};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Accessible, Element, Lifecycle, View};
use crate::environment::{ControlContentStyle, ForegroundColor, Tint as EnvTint};
use crate::icon::{IconError, SymbolDocument, SymbolPalette};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::DirtyRegistry;
use crate::render::{PathCommand, Primitive, RenderContext, VectorSupersamplingPolicy};
use crate::scheduler::SchedulerBinding;
use crate::style::{Color, Stroke};

/// Built-in symbol effect.
#[derive(Debug, Clone, PartialEq)]
pub enum SymbolEffect {
    /// Repeating opacity pulse.
    Pulse {
        /// Minimum opacity at the middle of the cycle.
        min_opacity: f32,
        /// Complete authored animation from minimum to full opacity.
        /// Use `repeat_forever(true)` for a continuous pulse.
        animation: AnimationSpec,
    },
}

impl SymbolEffect {
    /// Create a default pulse effect.
    #[inline]
    pub fn pulse() -> Self {
        let animation = AnimationSpec::tween(Duration::from_millis(450), Curve::EaseInOut)
            .repeat_forever(true)
            .expect("a finite non-immediate pulse may repeat forever");
        Self::Pulse {
            min_opacity: 0.55,
            animation,
        }
    }

    /// Mark this symbol effect as essential so reduced-motion policy keeps it active.
    #[must_use]
    pub fn essential(self) -> Self {
        match self {
            Self::Pulse {
                min_opacity,
                animation,
            } => Self::Pulse {
                min_opacity,
                animation: animation.essential(),
            },
        }
    }

    fn min_opacity(&self) -> f32 {
        match self {
            Self::Pulse { min_opacity, .. } => min_opacity.clamp(0.0, 1.0),
        }
    }

    fn animation(&self) -> &AnimationSpec {
        match self {
            Self::Pulse { animation, .. } => animation,
        }
    }
}

fn resolved_symbol_effect(
    effect: Option<&SymbolEffect>,
    ctx: &BuildContext<'_>,
) -> Option<ResolvedAnimationSpec> {
    let effect = effect?;
    let transaction = Transaction::default()
        .with_policy(ctx.animation_policy())
        .merged(ctx.transaction());
    if transaction.disables_animations() {
        None
    } else {
        effect
            .animation()
            .resolve(transaction.policy(), AnimationChannel::Opacity)
    }
}

/// Start, restart or clear the effect's opacity run. A mounted element
/// passes the scheduler and subscriber it kept from mount, so an effect that
/// appears on a rebuild gets its controller then; before mount the run is
/// recorded and replayed at mount.
fn configure_symbol_effect(
    opacity: &mut AnimatedField<f32>,
    effect: Option<&SymbolEffect>,
    animation: Option<ResolvedAnimationSpec>,
    scheduler: Option<&Arc<SchedulerBinding>>,
    subscriber: Option<(&Arc<DirtyRegistry>, ElementId)>,
) {
    match (effect, animation) {
        (Some(effect), Some(animation)) => {
            opacity.reset_to(effect.min_opacity());
            opacity.set_target_attaching(
                1.0,
                Some(animation),
                scheduler,
                subscriber,
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        _ => opacity.reset_to(1.0),
    }
}

/// A view that renders a native symbol document.
#[derive(Debug, Clone)]
pub struct SymbolView {
    document: Arc<SymbolDocument>,
    palette: SymbolPalette,
    explicit_palette: bool,
    variant: Option<String>,
    fixed_size: Option<Size>,
    accessibility_label: Option<String>,
    effect: Option<SymbolEffect>,
    crisp_edges: bool,
}

impl SymbolView {
    /// Create a new symbol view.
    #[inline]
    pub fn new(document: Arc<SymbolDocument>) -> Self {
        Self {
            document,
            palette: SymbolPalette::default(),
            explicit_palette: false,
            variant: None,
            fixed_size: None,
            accessibility_label: None,
            effect: None,
            crisp_edges: true,
        }
    }

    /// Apply a monochrome tint through the primary/secondary/tertiary roles.
    #[inline]
    pub fn tint(mut self, color: Color) -> Self {
        self.palette = SymbolPalette::monochrome(color);
        self.explicit_palette = true;
        self
    }

    /// Apply an explicit role palette.
    #[inline]
    pub fn palette(mut self, palette: SymbolPalette) -> Self {
        self.palette = palette;
        self.explicit_palette = true;
        self
    }

    /// Select a named variant.
    #[inline]
    pub fn variant(mut self, variant: impl Into<String>) -> Self {
        self.variant = Some(variant.into());
        self
    }

    /// Set an explicit layout size.
    #[inline]
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.fixed_size = Some(Size::new(width, height));
        self
    }

    /// Set an explicit layout size.
    #[inline]
    pub fn fixed_size(mut self, size: Size) -> Self {
        self.fixed_size = Some(size);
        self
    }

    /// Set an accessibility label for this symbol instance.
    #[inline]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Apply a symbol effect.
    #[inline]
    pub fn symbol_effect(mut self, effect: SymbolEffect) -> Self {
        self.effect = Some(effect);
        self
    }

    /// Set whether symbolic output should snap strokes and outline coordinates
    /// to whole-pixel boundaries at common symbol sizes.
    ///
    /// This is enabled by default for native UI chrome. Disable it for
    /// artwork-like icons whose exact geometric scaling matters more than
    /// edge crispness.
    #[inline]
    pub fn crisp_edges(mut self, enabled: bool) -> Self {
        self.crisp_edges = enabled;
        self
    }

    fn resolved_palette(&self, ctx: &BuildContext<'_>) -> SymbolPalette {
        if self.explicit_palette {
            return self.palette;
        }
        if let Some(tint) = ctx.get::<EnvTint>() {
            return SymbolPalette::monochrome(tint.0);
        }
        if let Some(fg) = ctx.get::<ForegroundColor>() {
            return SymbolPalette::monochrome(fg.0);
        }
        ctx.get::<ControlContentStyle>()
            .map_or(self.palette, |style| style.icon_palette)
    }
}

impl View for SymbolView {
    type Element = SymbolElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let palette = self.resolved_palette(ctx);
        let effect_animation = resolved_symbol_effect(self.effect.as_ref(), ctx);
        let mut effect_opacity = AnimatedField::new(1.0);
        configure_symbol_effect(
            &mut effect_opacity,
            self.effect.as_ref(),
            effect_animation.clone(),
            None,
            None,
        );
        SymbolElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: Arc::clone(&self.document),
            palette,
            animated_palette: AnimatedField::new(palette),
            variant: self.variant.clone(),
            fixed_size: self.fixed_size,
            accessibility_label: self.accessibility_label.clone(),
            effect: self.effect.clone(),
            crisp_edges: self.crisp_edges,
            effect_animation,
            effect_opacity,
            scheduler: None,
            dirty_registry: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let effect_animation = resolved_symbol_effect(self.effect.as_ref(), ctx);
        let effect_changed =
            element.effect != self.effect || element.effect_animation != effect_animation;
        let changed = !Arc::ptr_eq(&element.document, &self.document)
            || element.palette != self.resolved_palette(ctx)
            || element.variant != self.variant
            || element.fixed_size != self.fixed_size
            || element.accessibility_label != self.accessibility_label
            || effect_changed
            || element.crisp_edges != self.crisp_edges;

        let palette = self.resolved_palette(ctx);
        if effect_changed {
            configure_symbol_effect(
                &mut element.effect_opacity,
                self.effect.as_ref(),
                effect_animation.clone(),
                element.scheduler.as_ref(),
                element
                    .dirty_registry
                    .as_ref()
                    .map(|registry| (registry, element.id)),
            );
        }

        element.document = Arc::clone(&self.document);
        element.animated_palette.set_target_attaching(
            palette,
            ctx.transaction_ref()
                .effective_animation(AnimationChannel::Color),
            element.scheduler.as_ref(),
            element
                .dirty_registry
                .as_ref()
                .map(|registry| (registry, element.id)),
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        element.palette = palette;
        element.variant = self.variant.clone();
        element.fixed_size = self.fixed_size;
        element.accessibility_label = self.accessibility_label.clone();
        element.effect = self.effect.clone();
        element.crisp_edges = self.crisp_edges;
        element.effect_animation = effect_animation;

        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing [`SymbolView`].
pub struct SymbolElement {
    id: ElementId,
    dirty: DirtyFlags,
    document: Arc<SymbolDocument>,
    palette: SymbolPalette,
    animated_palette: AnimatedField<SymbolPalette>,
    variant: Option<String>,
    fixed_size: Option<Size>,
    accessibility_label: Option<String>,
    effect: Option<SymbolEffect>,
    crisp_edges: bool,
    effect_animation: Option<ResolvedAnimationSpec>,
    effect_opacity: AnimatedField<f32>,
    /// Cached at [`Self::on_mount`] so `rebuild` can attach a field's
    /// controller when the field's first animated change arrives.
    scheduler: Option<Arc<SchedulerBinding>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
}

impl Element for SymbolElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Intrinsic sizing: the symbol's natural size (or a pinned size),
        // clamped into the incoming constraints.
        let intrinsic = self.fixed_size.unwrap_or_else(|| self.document.size());
        constraints.constrain(intrinsic)
    }

    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        self.fixed_size
            .map_or_else(|| self.document.size().width, |size| size.width)
    }

    fn max_intrinsic_height(&self, _width: f32) -> f32 {
        self.fixed_size
            .map_or_else(|| self.document.size().height, |size| size.height)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let document_size = self.document.size();
        if size.width <= 0.0
            || size.height <= 0.0
            || document_size.width <= 0.0
            || document_size.height <= 0.0
        {
            return;
        }

        let scale = (size.width / document_size.width).min(size.height / document_size.height);
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }

        let palette = self.animated_palette.value();

        // Route monochrome symbols through the rasterize-to-texture cache so
        // small icons get resvg's analytic AA instead of Lyon's mesh +
        // feather-band. Falls back to the live primitive path when the
        // document has no preserved SVG source, the palette has distinct
        // role colors, or no preserved graphic is available. Tint and effect
        // opacity are composite uniforms and never fragment the raster cache.
        let effect_opacity = self.effect_opacity.value().clamp(0.0, 1.0);
        if is_monochrome_palette(palette)
            && let Some(graphic) = self.document.as_graphic()
        {
            let start = ctx.primitive_count();
            let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
            ctx.draw_static_graphic_with_tint(
                graphic,
                bounds,
                crate::graphic::GraphicFit::Contain,
                crate::graphic::GraphicQuality::Symbolic,
                Some(palette.primary),
            );
            if effect_opacity < 1.0 {
                ctx.multiply_opacity_from(start, effect_opacity);
            }
            return;
        }

        let Ok(mut primitives) = self
            .document
            .primitives_for_variant(self.variant.as_deref(), palette)
        else {
            return;
        };

        if effect_opacity < 1.0 {
            for primitive in &mut primitives {
                primitive.multiply_opacity(effect_opacity);
            }
        }

        let should_snap = self.crisp_edges && is_symbolic_icon_size(document_size, size);
        let transform = icon_transform(document_size, size, scale, should_snap);

        if should_supersample_symbol(size) {
            ctx.with_vector_supersampling(VectorSupersamplingPolicy::SMALL_SYMBOLS, |ctx| {
                draw_symbol_primitives(ctx, &primitives, &transform, should_snap);
            });
        } else {
            draw_symbol_primitives(ctx, &primitives, &transform, should_snap);
        }
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Accessible for SymbolElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let label = self
            .accessibility_label
            .as_deref()
            .or_else(|| self.document.accessibility_label())?;
        Some(
            AccessibilityNode::new(AccessibilityRole::Generic)
                .element_id(self.id)
                .name(label),
        )
    }
}

fn icon_transform(document_size: Size, size: Size, scale: f32, snap_origin: bool) -> Transform2D {
    let x = (size.width - document_size.width * scale) * 0.5;
    let y = (size.height - document_size.height * scale) * 0.5;
    let origin = if snap_origin {
        Point::new(x.round(), y.round())
    } else {
        Point::new(x, y)
    };
    Transform2D::from_translation(origin).then(&Transform2D::scale_uniform(scale))
}

fn is_symbolic_icon_size(document_size: Size, size: Size) -> bool {
    if !is_nearly_equal(document_size.width, document_size.height)
        || !is_nearly_equal(size.width, size.height)
    {
        return false;
    }

    const SYMBOLIC_SIZES: [f32; 10] = [12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0, 32.0, 40.0, 48.0];
    SYMBOLIC_SIZES
        .iter()
        .any(|symbolic_size| is_nearly_equal(size.width, *symbolic_size))
}

fn is_nearly_equal(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.01
}

fn should_supersample_symbol(size: Size) -> bool {
    let edge = size.width.max(size.height);
    edge.is_finite() && edge <= VectorSupersamplingPolicy::SMALL_SYMBOLS.max_physical_edge
}

fn is_monochrome_palette(palette: crate::icon::IconPalette) -> bool {
    palette.primary == palette.secondary && palette.primary == palette.tertiary
}

fn draw_symbol_primitives(
    ctx: &mut RenderContext,
    primitives: &[Primitive],
    transform: &Transform2D,
    should_snap: bool,
) {
    for primitive in primitives {
        let mut primitive = primitive.transformed(transform);
        if should_snap {
            snap_icon_primitive(&mut primitive);
        }
        ctx.draw_primitive(&primitive);
    }
}

fn snap_icon_primitive(primitive: &mut Primitive) {
    match primitive {
        Primitive::Rect(rect) => {
            rect.bounds = snap_rect(rect.bounds);
            rect.stroke = rect.stroke.map(snap_stroke);
        }
        Primitive::Circle(circle) => {
            circle.center = snap_point(circle.center, circle.stroke.map_or(0.0, |s| s.width));
            circle.radius_x = snap_length(circle.radius_x);
            circle.radius_y = snap_length(circle.radius_y);
            circle.stroke = circle.stroke.map(snap_stroke);
        }
        Primitive::Line(line) => {
            line.stroke = snap_stroke(line.stroke);
            line.start = snap_point(line.start, line.stroke.width);
            line.end = snap_point(line.end, line.stroke.width);
        }
        Primitive::Path(path) => {
            if let Some(stroke) = path.stroke {
                let stroke = snap_stroke(stroke);
                if path.fill.is_none() {
                    for command in &mut path.commands {
                        *command = snap_path_command(*command, stroke.width);
                    }
                }
                path.stroke = Some(stroke);
            }
        }
        Primitive::Group(group) => {
            group.clip = group.clip.map(snap_rect);
            for child in &mut group.primitives {
                snap_icon_primitive(child);
            }
        }
        Primitive::Text(_)
        | Primitive::Shadow(_)
        | Primitive::Image(_)
        | Primitive::StaticGraphic(_)
        | Primitive::BackdropBlur(_)
        | Primitive::Shader(_) => {}
    }
}

fn snap_path_command(command: PathCommand, stroke_width: f32) -> PathCommand {
    match command {
        PathCommand::MoveTo(point) => PathCommand::MoveTo(snap_point(point, stroke_width)),
        PathCommand::LineTo(point) => PathCommand::LineTo(snap_point(point, stroke_width)),
        PathCommand::QuadTo(control, to) => PathCommand::QuadTo(
            snap_point(control, stroke_width),
            snap_point(to, stroke_width),
        ),
        PathCommand::CubicTo(control1, control2, to) => PathCommand::CubicTo(
            snap_point(control1, stroke_width),
            snap_point(control2, stroke_width),
            snap_point(to, stroke_width),
        ),
        PathCommand::Close => PathCommand::Close,
    }
}

fn snap_stroke(stroke: Stroke) -> Stroke {
    Stroke {
        width: snap_stroke_width(stroke.width),
        ..stroke
    }
}

fn snap_stroke_width(width: f32) -> f32 {
    if !width.is_finite() || width <= 0.0 {
        return width;
    }

    // Stroke widths below 1.0 logical pixel are renderable correctly
    // through the PathAA pipeline's smoothstep coverage, so preserve them
    // verbatim. At 1.0+ widths, rounding still yields the crisp pixel
    // alignment that integer-pixel hairlines depend on for half-pixel
    // coordinate snapping further down the stack.
    if width < 1.0 {
        return width;
    }
    width.round()
}

fn snap_point(point: Point, stroke_width: f32) -> Point {
    Point::new(
        snap_coordinate(point.x, stroke_width),
        snap_coordinate(point.y, stroke_width),
    )
}

fn snap_coordinate(value: f32, stroke_width: f32) -> f32 {
    if !value.is_finite() {
        return value;
    }

    let snapped_width = snap_stroke_width(stroke_width);
    let offset = if is_odd_pixel_width(snapped_width) {
        0.5
    } else {
        0.0
    };
    (value - offset).round() + offset
}

fn is_odd_pixel_width(width: f32) -> bool {
    width.is_finite() && (width.round() as i32).rem_euclid(2) == 1
}

fn snap_rect(rect: Rect) -> Rect {
    Rect::from_xywh(
        snap_length(rect.origin.x),
        snap_length(rect.origin.y),
        snap_length(rect.size.width),
        snap_length(rect.size.height),
    )
}

fn snap_length(value: f32) -> f32 {
    if value.is_finite() {
        value.round()
    } else {
        value
    }
}

impl From<IconError> for std::io::Error {
    fn from(error: IconError) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

impl Lifecycle for SymbolElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.animated_palette.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        // An effect configured before mount is pending here and starts now.
        self.effect_opacity.attach_if_pending(
            ctx,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
        self.dirty_registry = ctx.dirty_registry().cloned();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.animated_palette.detach();
        self.effect_opacity.detach();
        self.scheduler = None;
        self.dirty_registry = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    use crate::component::{Element, LayoutCtx, View};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::render::{GroupEffect, Primitive};

    fn symbol_from_svg(svg: &str) -> Arc<SymbolDocument> {
        Arc::new(SymbolDocument::from_svg(svg).unwrap())
    }

    /// Build a symbol document without preserving SVG source, so `render()`
    /// takes the live Lyon-tessellation path. Useful for asserting on
    /// the live path's primitives (snapping, palette mapping) instead of
    /// the rasterize-to-texture cache the default `from_svg` route now
    /// engages for monochrome icons.
    fn symbol_from_svg_via_layers(svg: &str) -> Arc<SymbolDocument> {
        let svg_doc = crate::svg::SvgDocument::from_str(svg).unwrap();
        let size = svg_doc.size();
        let primitives = svg_doc.primitives().to_vec();
        Arc::new(SymbolDocument::from_layers(
            size,
            vec![crate::icon::IconLayer::new(
                crate::icon::SymbolRole::Primary,
                primitives,
            )],
        ))
    }

    #[test]
    fn symbol_view_routes_monochrome_tint_through_raster_cache() {
        let document = symbol_from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000" fill-opacity="0.5"/>
            </svg>"##,
        );
        let view = SymbolView::new(document).tint(Color::RED).size(24.0, 24.0);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(24.0, 24.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("expected static graphic primitive from raster cache route");
        };
        assert_eq!(graphic.tint, Some(Color::RED));
    }

    #[test]
    fn symbol_view_renders_palette_mapped_paths_on_live_path() {
        // Construct via `from_layers` (no preserved SVG source) so the
        // render path stays on live Lyon tessellation, where palette
        // mapping rewrites primitive fills.
        let document = symbol_from_svg_via_layers(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000" fill-opacity="0.5"/>
            </svg>"##,
        );
        let view = SymbolView::new(document).tint(Color::RED).size(24.0, 24.0);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(24.0, 24.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::Group(group)] = render_ctx.primitives() else {
            panic!("expected vector supersampling group");
        };
        let [Primitive::Path(path)] = group.primitives.as_slice() else {
            panic!("expected path");
        };
        assert_eq!(path.fill, Some(Color::rgba(255, 0, 0, 128)));
    }

    #[test]
    fn symbol_view_snaps_symbolic_outline_strokes_by_default() {
        let document = symbol_from_svg_via_layers(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M4 12 H20" fill="none" stroke="#000" stroke-width="2"/>
            </svg>"##,
        );
        let view = SymbolView::new(document).size(18.0, 18.0);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(18.0, 18.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::Group(group)] = render_ctx.primitives() else {
            panic!("expected vector supersampling group");
        };
        assert_eq!(
            group.effect,
            Some(GroupEffect::VectorSupersample(
                VectorSupersamplingPolicy::SMALL_SYMBOLS
            ))
        );
        let [Primitive::Path(path)] = group.primitives.as_slice() else {
            panic!("expected path");
        };
        let stroke = path.stroke.expect("stroke");
        assert_eq!(stroke.width, 2.0);
    }

    #[test]
    fn symbol_view_can_disable_crisp_edge_snapping() {
        let document = symbol_from_svg_via_layers(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M4 12 H20" fill="none" stroke="#000" stroke-width="2"/>
            </svg>"##,
        );
        let view = SymbolView::new(document)
            .size(18.0, 18.0)
            .crisp_edges(false);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(18.0, 18.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::Group(group)] = render_ctx.primitives() else {
            panic!("expected vector supersampling group");
        };
        let [Primitive::Path(path)] = group.primitives.as_slice() else {
            panic!("expected path");
        };
        let stroke = path.stroke.expect("stroke");
        assert!((stroke.width - 1.5).abs() <= f32::EPSILON);
    }

    #[test]
    fn small_symbols_on_live_path_render_inside_vector_supersampling_group() {
        // Build via `from_layers` so the render path stays on live
        // tessellation; this keeps coverage on the supersampling-group
        // gating. Default-route (from_svg) symbols now go through the
        // rasterize-to-texture cache instead, covered by
        // `symbol_view_routes_monochrome_tint_through_raster_cache`.
        let document = symbol_from_svg_via_layers(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" viewBox="0 0 16 16">
                <path d="M8 16A8 8 0 1 0 8 0a8 8 0 0 0 0 16m.93-9.412-1 4.705c-.07.34.029.533.304.533.194 0 .487-.07.686-.246l-.088.416c-.287.346-.92.598-1.465.598-.703 0-1.002-.422-.808-1.319l.738-3.468c.064-.293.006-.399-.287-.47l-.451-.081.082-.381 2.29-.287zM8 5.5a1 1 0 1 1 0-2 1 1 0 0 1 0 2"/>
            </svg>"#,
        );
        let view = SymbolView::new(document).size(14.0, 14.0);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(14.0, 14.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::Group(group)] = render_ctx.primitives() else {
            panic!("expected vector supersampling group");
        };
        assert_eq!(
            group.effect,
            Some(GroupEffect::VectorSupersample(
                VectorSupersamplingPolicy::SMALL_SYMBOLS
            ))
        );
        assert!(matches!(group.primitives.as_slice(), [Primitive::Path(_)]));
    }

    #[test]
    fn sixteen_pixel_icons_are_symbolic_crisp_edge_targets() {
        assert!(is_symbolic_icon_size(
            Size::new(16.0, 16.0),
            Size::new(16.0, 16.0)
        ));
        let transform = icon_transform(Size::new(16.0, 16.0), Size::new(16.0, 16.0), 1.0, true);

        assert_eq!(transform.transform_point(Point::ZERO), Point::ZERO);
    }

    #[tokio::test]
    async fn symbol_effect_pulse_is_driven_by_one_resolved_controller() {
        use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry);
        let pulse = AnimationSpec::linear(Duration::from_millis(500))
            .repeat_forever(true)
            .expect("a finite tween can repeat forever");
        let view = SymbolView::new(unit_symbol()).symbol_effect(SymbolEffect::Pulse {
            min_opacity: 0.5,
            animation: pulse,
        });
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element = view.build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);

        scheduler.fire_at(t0);
        assert_eq!(element.effect_opacity.value(), 0.5);
        scheduler.fire_at(t0 + Duration::from_millis(500));
        assert_eq!(element.effect_opacity.value(), 1.0);
        scheduler.fire_at(t0 + Duration::from_secs(1));
        assert_eq!(element.effect_opacity.value(), 0.5);
        assert!(element.effect_opacity.is_animating());
        assert!(
            scheduler.registration_stats().finite == 0,
            "repeat-forever pulse must be registered as continuous"
        );
    }

    #[tokio::test]
    async fn active_monochrome_symbol_pulse_uses_static_graphic_zero_alloc_after_warmup() {
        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry);
        let view = SymbolView::new(unit_symbol())
            .tint(Color::RED)
            .size(24.0, 24.0)
            .symbol_effect(SymbolEffect::pulse());
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(225));
        let effect_opacity = element.effect_opacity.value();
        assert!(effect_opacity > 0.55 && effect_opacity < 1.0);

        let size = element.layout(
            BoxConstraints::tight(Size::new(24.0, 24.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);
        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("active monochrome pulse must retain the static-graphic cache route");
        };
        assert!((graphic.opacity - effect_opacity).abs() < 1e-6);

        render_ctx.clear();
        let _warm_thread_counter = crate::alloc_counter::AllocSnapshot::current_thread();
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        element.render(&mut render_ctx, size);
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(
            delta.allocs, 0,
            "warmed static-symbol pulse render must be allocation-free",
        );
        assert!(matches!(
            render_ctx.primitives(),
            [Primitive::StaticGraphic(_)]
        ));
    }

    /// A scheduler on a fixed clock, the registry it redraws through, and the
    /// instant the clock starts at.
    fn fixed_clock_scheduler() -> (Arc<SchedulerBinding>, Arc<DirtyRegistry>, Instant) {
        use crate::animation::{AnimationClock, FakeAnimationClock};

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let scheduler = SchedulerBinding::new(clock, crate::app::wake::WakeSlot::new());
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        (scheduler, registry, t0)
    }

    fn mount(
        symbol: &mut SymbolElement,
        scheduler: &Arc<SchedulerBinding>,
        registry: &Arc<DirtyRegistry>,
    ) {
        use crate::component::Lifecycle;

        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry.clone());
        mount.set_current_element_id(Some(symbol.id));
        symbol.on_mount(&mut mount);
    }

    fn attached_fields(symbol: &SymbolElement) -> usize {
        usize::from(symbol.animated_palette.is_attached())
            + usize::from(symbol.effect_opacity.is_attached())
    }

    #[tokio::test]
    async fn mounting_and_unmounting_symbols_without_an_effect_allocates_and_frees_nothing() {
        use crate::alloc_counter::AllocSnapshot;
        use crate::component::Lifecycle;

        const SYMBOLS: usize = 16;
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let lifecycle = build_ctx.lifecycle_context();
        let view = SymbolView::new(unit_symbol()).tint(Color::RED);
        let mut symbols: Vec<_> = (0..SYMBOLS).map(|_| view.build(&mut build_ctx)).collect();
        let mut mount =
            MountContext::new(tokio::runtime::Handle::current(), harness.scheduler.clone())
                .with_dirty_registry(harness.registry.clone());
        let before = AllocSnapshot::current_thread();
        for symbol in &mut symbols {
            mount.set_current_element_id(Some(symbol.id));
            symbol.on_mount(&mut mount);
        }
        let mounted = AllocSnapshot::current_thread().delta_since(before);
        let controllers: usize = symbols.iter().map(attached_fields).sum();

        let before = AllocSnapshot::current_thread();
        for symbol in &mut symbols {
            symbol.on_unmount(&lifecycle);
        }
        let unmounted = AllocSnapshot::current_thread().delta_since(before);
        eprintln!(
            "SymbolView without an effect: {} allocations and {} bytes to mount, {} frees to \
             unmount, {controllers} controllers, for {SYMBOLS} symbols",
            mounted.allocs, mounted.alloc_bytes, unmounted.deallocs
        );
        assert_eq!(controllers, 0);
        assert_eq!(mounted.allocs, 0);
        assert_eq!((unmounted.allocs, unmounted.deallocs), (0, 0));
        assert_eq!(harness.scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn the_first_animated_tint_change_samples_like_an_eagerly_attached_field() {
        use crate::component::Lifecycle;
        use crate::frame::{Activity, Lane};

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let (scheduler, registry, t0) = fixed_clock_scheduler();
        let mut build_ctx = harness.build_context(&env);
        let document = unit_symbol();
        let view = |tint| SymbolView::new(Arc::clone(&document)).tint(tint);
        let palette = SymbolPalette::monochrome;
        let mut symbol = view(Color::RED).build(&mut build_ctx);
        mount(&mut symbol, &scheduler, &registry);
        assert_eq!(attached_fields(&symbol), 0);
        let mut eager = AnimatedField::new(palette(Color::RED));
        eager.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);

        build_ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let resolved = build_ctx
            .transaction_ref()
            .effective_animation(AnimationChannel::Color);
        let created = AnimatedField::<SymbolPalette>::test_controller_creations();
        view(Color::BLUE).rebuild(&mut symbol, &mut build_ctx);
        eager.set_target(palette(Color::BLUE), resolved.clone());
        assert_eq!(
            AnimatedField::<SymbolPalette>::test_controller_creations(),
            created + 1
        );
        assert!(!symbol.effect_opacity.is_attached());
        assert_eq!(symbol.animated_palette.value(), palette(Color::RED));
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(scheduler.registration_stats().layout, 0);
        for ms in [0, 10, 30, 50] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(symbol.animated_palette.value(), eager.value(), "at {ms} ms");
        }
        assert_ne!(symbol.animated_palette.value(), palette(Color::RED));
        assert_ne!(symbol.animated_palette.value(), palette(Color::BLUE));
        assert!(registry.is_paint_only(symbol.id));

        // A change in flight continues from the sampled palette.
        view(Color::GREEN).rebuild(&mut symbol, &mut build_ctx);
        eager.set_target(palette(Color::GREEN), resolved);
        for ms in [50, 60, 90, 150, 200] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(symbol.animated_palette.value(), eager.value(), "at {ms} ms");
        }
        assert_eq!(symbol.animated_palette.value(), palette(Color::GREEN));
        assert_eq!(scheduler.registration_stats().firing(), 0);

        // A field that came to rest animates again with the same controller.
        view(Color::RED).rebuild(&mut symbol, &mut build_ctx);
        assert_eq!(
            AnimatedField::<SymbolPalette>::test_controller_creations(),
            created + 1
        );
        assert_eq!(scheduler.registration_stats().firing(), 1);
        symbol.on_unmount(&build_ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_tint_animated_before_mount_replays_at_mount() {
        use crate::component::Lifecycle;

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let (scheduler, registry, t0) = fixed_clock_scheduler();
        let mut build_ctx = harness.build_context(&env);
        let document = unit_symbol();
        let view = |tint| SymbolView::new(Arc::clone(&document)).tint(tint);
        let palette = SymbolPalette::monochrome;
        let mut symbol = view(Color::RED).build(&mut build_ctx);
        build_ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        view(Color::BLUE).rebuild(&mut symbol, &mut build_ctx);
        assert_eq!(attached_fields(&symbol), 0);
        assert!(symbol.animated_palette.is_animating());

        mount(&mut symbol, &scheduler, &registry);
        assert!(symbol.animated_palette.is_attached());
        assert_eq!(symbol.animated_palette.value(), palette(Color::RED));
        assert_eq!(scheduler.registration_stats().firing(), 1);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        assert_ne!(symbol.animated_palette.value(), palette(Color::RED));
        assert_ne!(symbol.animated_palette.value(), palette(Color::BLUE));
        assert!(registry.is_paint_only(symbol.id));
        scheduler.fire_at(t0 + Duration::from_millis(100));
        assert_eq!(symbol.animated_palette.value(), palette(Color::BLUE));
        symbol.on_unmount(&build_ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_tint_change_without_an_animation_builds_no_controller() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let (scheduler, registry, _t0) = fixed_clock_scheduler();
        let mut build_ctx = harness.build_context(&env);
        let document = unit_symbol();
        let view = |tint| SymbolView::new(Arc::clone(&document)).tint(tint);
        let mut symbol = view(Color::RED).build(&mut build_ctx);
        mount(&mut symbol, &scheduler, &registry);

        let created = AnimatedField::<SymbolPalette>::test_controller_creations();
        assert!(view(Color::BLUE).rebuild(&mut symbol, &mut build_ctx));
        assert_eq!(
            symbol.animated_palette.value(),
            SymbolPalette::monochrome(Color::BLUE)
        );
        assert_eq!(attached_fields(&symbol), 0);

        // Nor does an animated rebuild that leaves the tint alone.
        build_ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        assert!(!view(Color::BLUE).rebuild(&mut symbol, &mut build_ctx));
        assert_eq!(attached_fields(&symbol), 0);
        assert_eq!(
            AnimatedField::<SymbolPalette>::test_controller_creations(),
            created
        );
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn an_effect_that_appears_on_a_rebuild_pulses_like_an_eagerly_attached_field() {
        use crate::component::Lifecycle;
        use crate::frame::{Activity, Lane};

        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let (scheduler, registry, t0) = fixed_clock_scheduler();
        let mut build_ctx = harness.build_context(&env);
        let mut symbol = SymbolView::new(unit_symbol()).build(&mut build_ctx);
        mount(&mut symbol, &scheduler, &registry);
        assert_eq!(attached_fields(&symbol), 0);
        let mut eager = AnimatedField::new(1.0_f32);
        eager.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);

        let effect = SymbolEffect::Pulse {
            min_opacity: 0.5,
            animation: AnimationSpec::linear(Duration::from_millis(500))
                .repeat_forever(true)
                .expect("a finite tween can repeat forever"),
        };
        let resolved = resolved_symbol_effect(Some(&effect), &build_ctx);
        assert!(resolved.is_some());
        let created = AnimatedField::<f32>::test_controller_creations();
        SymbolView::new(unit_symbol())
            .symbol_effect(effect.clone())
            .rebuild(&mut symbol, &mut build_ctx);
        eager.reset_to(0.5);
        eager.set_target(1.0, resolved);
        assert_eq!(
            AnimatedField::<f32>::test_controller_creations(),
            created + 1
        );
        assert!(!symbol.animated_palette.is_attached());
        assert_eq!(symbol.effect_opacity.value(), 0.5);
        assert_eq!(scheduler.registration_stats().finite, 0);
        assert_eq!(scheduler.registration_stats().layout, 0);
        for ms in [0, 100, 250, 500, 750, 1000, 1100] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(symbol.effect_opacity.value(), eager.value(), "at {ms} ms");
        }
        assert!(symbol.effect_opacity.value() > 0.5 && symbol.effect_opacity.value() < 1.0);
        assert!(registry.is_paint_only(symbol.id));

        // Without its effect the symbol is opaque and at rest again.
        SymbolView::new(unit_symbol()).rebuild(&mut symbol, &mut build_ctx);
        assert_eq!(symbol.effect_opacity.value(), 1.0);
        assert!(!symbol.effect_opacity.is_animating());
        assert_eq!(
            scheduler.registration_stats().firing(),
            1,
            "the eager field"
        );

        // The effect comes back on the controller the symbol already has.
        SymbolView::new(unit_symbol())
            .symbol_effect(effect)
            .rebuild(&mut symbol, &mut build_ctx);
        assert_eq!(
            AnimatedField::<f32>::test_controller_creations(),
            created + 1
        );
        assert!(symbol.effect_opacity.is_animating());
        symbol.on_unmount(&build_ctx.lifecycle_context());
        eager.detach();
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    /// The resolved controller drives the never-settling pulse and must mark
    /// its own registration endless, not finite work. Settle-based test
    /// harnesses (`pump_until_idle`) treat finite registrations as "animation
    /// still settling" and would hang forever on any UI that shows a
    /// pulsing icon. This is the Spinner / ProgressBar / PulseOpacity
    /// contract (audit J2).
    #[tokio::test]
    async fn symbol_effect_ticker_is_continuous_not_bounded() {
        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::component::Lifecycle;
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let tx = crate::app::wake::WakeSlot::new();
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        let runtime = tokio::runtime::Handle::current();
        let mut mount_ctx =
            MountContext::new(runtime, scheduler.clone()).with_dirty_registry(registry);

        let document = symbol_from_svg(
            r##"<svg width="1" height="1" viewBox="0 0 1 1">
                <path d="M0 0 H1 V1 H0 Z" fill="#000"/>
            </svg>"##,
        );
        let view = SymbolView::new(document).symbol_effect(SymbolEffect::pulse());
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&env);
        let mut element = view.build(&mut build_ctx);
        mount_ctx.set_current_element_id(Some(element.id));
        element.on_mount(&mut mount_ctx);

        assert!(
            scheduler.registration_stats().finite == 0,
            "symbol-effect controller must be continuous, not bounded work",
        );
    }

    #[test]
    fn symbol_accessibility_uses_instance_label() {
        let document = symbol_from_svg(
            r##"<svg width="1" height="1" viewBox="0 0 1 1">
                <path d="M0 0 H1 V1 H0 Z" fill="#000"/>
            </svg>"##,
        );
        let view = SymbolView::new(document).accessibility_label("Widget library");
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let element = view.build(&mut build_ctx);

        assert_eq!(
            element.accessibility().unwrap().name.as_deref(),
            Some("Widget library")
        );
    }

    #[test]
    fn symbol_effect_respects_reduced_motion_policy() {
        use crate::animation::{AnimationChannel, AnimationPolicy};

        let effect = SymbolEffect::pulse();
        let reduced = effect
            .animation()
            .resolve(AnimationPolicy::ReducedMotion, AnimationChannel::Opacity)
            .expect("reduced motion preserves a finite courtesy opacity fade");
        assert_ne!(
            Some(reduced),
            effect
                .animation()
                .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
            "non-essential forever pulse must not remain continuous under reduced motion",
        );
        assert_eq!(
            effect
                .animation()
                .resolve(AnimationPolicy::Disabled, AnimationChannel::Opacity),
            None,
        );

        let essential = effect.essential();
        assert_eq!(
            essential
                .animation()
                .resolve(AnimationPolicy::ReducedMotion, AnimationChannel::Opacity),
            essential
                .animation()
                .resolve(AnimationPolicy::Normal, AnimationChannel::Opacity),
            "essential pulse preserves its authored repeat-forever spec",
        );
    }

    fn unit_symbol() -> Arc<SymbolDocument> {
        symbol_from_svg(
            r##"<svg width="1" height="1" viewBox="0 0 1 1">
                <path d="M0 0 H1 V1 H0 Z" fill="#000"/>
            </svg>"##,
        )
    }

    #[test]
    fn env_tint_drives_symbol_palette_when_no_explicit_palette() {
        let mut env = Environment::new();
        env.insert(EnvTint(Color::RED));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = SymbolView::new(unit_symbol());
        let element = view.build(&mut build_ctx);
        assert_eq!(element.palette, SymbolPalette::monochrome(Color::RED));
    }

    #[test]
    fn env_foreground_color_drives_symbol_palette_when_tint_unset() {
        let mut env = Environment::new();
        env.insert(ForegroundColor(Color::BLUE));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = SymbolView::new(unit_symbol());
        let element = view.build(&mut build_ctx);
        assert_eq!(element.palette, SymbolPalette::monochrome(Color::BLUE));
    }

    #[test]
    fn env_tint_takes_precedence_over_env_foreground_color() {
        let mut env = Environment::new();
        env.insert(EnvTint(Color::RED));
        env.insert(ForegroundColor(Color::BLUE));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = SymbolView::new(unit_symbol());
        let element = view.build(&mut build_ctx);
        assert_eq!(element.palette, SymbolPalette::monochrome(Color::RED));
    }

    #[test]
    fn explicit_symbol_tint_wins_over_env_tint() {
        let mut env = Environment::new();
        env.insert(EnvTint(Color::RED));
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let view = SymbolView::new(unit_symbol()).tint(Color::BLUE);
        let element = view.build(&mut build_ctx);
        assert_eq!(element.palette, SymbolPalette::monochrome(Color::BLUE));
    }

    #[test]
    fn snap_stroke_width_preserves_sub_pixel_widths() {
        // Prior to PathAA + LineAA, this clamped to 1.0 because the
        // geometric feather pipeline couldn't render sub-pixel strokes
        // correctly. With shader-side coverage the natural width must
        // flow through unchanged.
        assert!((super::snap_stroke_width(0.25) - 0.25).abs() < 1e-6);
        assert!((super::snap_stroke_width(0.5) - 0.5).abs() < 1e-6);
        assert!((super::snap_stroke_width(0.75) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn snap_stroke_width_rounds_integer_pixel_widths() {
        // At >=1.0px the rounding-to-integer behaviour stays in effect so
        // crisp 1px / 2px hairlines still snap to integer alignment.
        assert_eq!(super::snap_stroke_width(1.0), 1.0);
        assert_eq!(super::snap_stroke_width(1.4), 1.0);
        assert_eq!(super::snap_stroke_width(1.6), 2.0);
        assert_eq!(super::snap_stroke_width(2.0), 2.0);
    }

    #[test]
    fn snap_stroke_width_rejects_invalid_inputs() {
        assert_eq!(super::snap_stroke_width(0.0), 0.0);
        assert_eq!(super::snap_stroke_width(-1.0), -1.0);
        assert!(super::snap_stroke_width(f32::NAN).is_nan());
    }
}
