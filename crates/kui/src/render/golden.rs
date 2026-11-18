//! Deterministic primitive snapshots for regression testing.
//!
//! [`primitive_signature`] flattens a slice of [`Primitive`]s into a stable,
//! human-readable text form. The snapshot intentionally skips fields that
//! vary across runs (raw memory addresses, internal IDs) and rounds floats
//! to two decimals so trivial computation noise does not flip the snapshot.
//!
//! Pair with [`assert_primitives_snapshot`] inside `#[test]`s. On first run
//! (or after `KUI_UPDATE_GOLDEN=1`), the helper writes the snapshot to disk
//! under `tests/golden/<id>.txt`. On subsequent runs it diffs the live
//! signature against the committed file and fails with a unified diff.
//!
//! This is *not* a pixel-diff harness — it captures the renderer's logical
//! output, not GPU output. That is the right granularity for catching
//! reconciler / layout / modifier regressions in Phase 3 composites without
//! needing a real wgpu device in the test process.

use std::fmt::Write as _;

use crate::render::Primitive;

/// Compute a deterministic signature for a slice of primitives.
///
/// The signature is a multi-line string, one primitive per line at the top
/// level. Groups are nested with two-space indentation per depth level so
/// hierarchies stay legible. Floats are rounded to two decimals (sufficient
/// for layout regressions; not sufficient for sub-pixel work).
#[must_use]
pub fn primitive_signature(primitives: &[Primitive]) -> String {
    let mut out = String::new();
    write_primitives(&mut out, primitives, 0);
    out
}

fn write_primitives(out: &mut String, primitives: &[Primitive], depth: usize) {
    for primitive in primitives {
        write_primitive(out, primitive, depth);
    }
}

fn write_primitive(out: &mut String, primitive: &Primitive, depth: usize) {
    let indent = "  ".repeat(depth);
    match primitive {
        // Audit J10a: every geometric arm prints WORLD-equivalent values.
        // Primitives store local bounds + a transform since the
        // local-space migration; printing local bounds would freeze every
        // transformed primitive at (0,0 WxH) and the goldens would stop
        // catching position regressions.
        Primitive::Rect(r) => write_rect(out, &indent, r),
        Primitive::Circle(c) => {
            // CirclePrimitive carries no transform: center/radii are
            // emitted in world space already.
            let _ = writeln!(
                out,
                "{indent}circle center=({:.2},{:.2}) rx={:.2} ry={:.2} fill={} stroke={}",
                c.center.x,
                c.center.y,
                c.radius_x,
                c.radius_y,
                fmt_color(c.fill),
                fmt_stroke(c.stroke.as_ref()),
            );
        }
        Primitive::Line(l) => {
            let start = l.world_start();
            let end = l.world_end();
            let _ = writeln!(
                out,
                "{indent}line ({:.2},{:.2})->({:.2},{:.2}) stroke={}",
                start.x,
                start.y,
                end.x,
                end.y,
                fmt_stroke_scaled(Some(&l.stroke), l.transform.scale_factor()),
            );
        }
        Primitive::Text(t) => {
            // C1 Phase 5(Text): print world-equivalent values so snapshots
            // stay stable across the migration (position and style metrics
            // are now stored in local CSS points + transform).
            let pos = t.world_position();
            let scale = t.transform.scale_factor();
            let font_size = t.style.font_size * scale;
            let _ = writeln!(
                out,
                "{indent}text \"{}\" at=({:.2},{:.2}) size={:.2} weight={:?}",
                t.content.replace('\n', "\\n"),
                pos.x,
                pos.y,
                font_size,
                t.style.shape.weight,
            );
        }
        Primitive::Path(p) => {
            let _ = writeln!(
                out,
                "{indent}path commands={} bounds={} fill={} stroke={}",
                p.commands.len(),
                p.world_bounds()
                    .map_or_else(|| "none".to_string(), fmt_rect),
                fmt_color(p.fill),
                fmt_stroke_scaled(p.stroke.as_ref(), p.transform.scale_factor()),
            );
        }
        Primitive::Group(g) => {
            let _ = writeln!(
                out,
                "{indent}group children={} clip={} effect={}",
                g.primitives.len(),
                g.clip.map_or("none".to_string(), fmt_rect),
                g.effect
                    .as_ref()
                    .map_or_else(|| "none".to_string(), |e| format!("{e:?}")),
            );
            write_primitives(out, &g.primitives, depth + 1);
        }
        Primitive::Shadow(s) => {
            let _ = writeln!(
                out,
                "{indent}shadow {} blur={:.2} color={}",
                fmt_rect(s.world_bounds()),
                s.shadow.blur_radius * s.transform.scale_factor(),
                fmt_color(Some(s.shadow.color)),
            );
        }
        Primitive::Image(i) => {
            let _ = writeln!(
                out,
                "{indent}image {} opacity={:.2}",
                fmt_rect(i.world_bounds()),
                i.opacity,
            );
        }
        Primitive::StaticGraphic(s) => {
            let _ = writeln!(
                out,
                "{indent}static_graphic {} opacity={:.2}",
                fmt_rect(s.world_bounds()),
                s.opacity,
            );
        }
        Primitive::BackdropBlur(b) => {
            let _ = writeln!(
                out,
                "{indent}backdrop_blur {} radius={:.2}",
                fmt_rect(b.world_bounds()),
                b.radius * b.transform.scale_factor(),
            );
        }
        Primitive::Shader(s) => {
            let _ = writeln!(
                out,
                "{indent}shader id={} {} uniforms_bytes={}",
                s.shader_id.raw(),
                fmt_rect(s.world_bounds()),
                s.uniforms.bytes().len(),
            );
        }
    }
}

fn write_rect(out: &mut String, indent: &str, r: &crate::render::RectPrimitive) {
    let scale = r.transform.scale_factor();
    let _ = writeln!(
        out,
        "{indent}rect {} fill={} stroke={} radii={}",
        fmt_rect(r.world_bounds()),
        fmt_paint(r.fill.as_ref()),
        fmt_stroke_scaled(r.stroke.as_ref(), scale),
        fmt_corners([
            r.corner_radii.top_left * scale,
            r.corner_radii.top_right * scale,
            r.corner_radii.bottom_right * scale,
            r.corner_radii.bottom_left * scale,
        ]),
    );
}

fn fmt_rect(rect: crate::layout::Rect) -> String {
    format!(
        "[{:.2},{:.2} {:.2}x{:.2}]",
        rect.origin.x, rect.origin.y, rect.size.width, rect.size.height
    )
}

fn fmt_paint(paint: Option<&crate::style::Paint>) -> String {
    match paint {
        None => "none".into(),
        Some(crate::style::Paint::Solid(c)) => fmt_color(Some(*c)),
        Some(other) => format!("{other:?}"),
    }
}

fn fmt_color(color: Option<crate::style::Color>) -> String {
    match color {
        None => "none".into(),
        Some(c) => format!("#{:02x}{:02x}{:02x}{:02x}", c.r, c.g, c.b, c.a),
    }
}

fn fmt_stroke(stroke: Option<&crate::style::Stroke>) -> String {
    fmt_stroke_scaled(stroke, 1.0)
}

/// Stroke with its width resolved through the primitive's transform
/// scale, so the printed value is the world-equivalent width (J10a).
fn fmt_stroke_scaled(stroke: Option<&crate::style::Stroke>, scale: f32) -> String {
    match stroke {
        None => "none".into(),
        Some(s) => format!("{}@{:.2}", fmt_color(Some(s.color)), s.width * scale),
    }
}

fn fmt_corners(radii: [f32; 4]) -> String {
    if radii.iter().all(|&r| (r - radii[0]).abs() < 0.01) {
        format!("{:.2}", radii[0])
    } else {
        format!(
            "tl={:.2},tr={:.2},br={:.2},bl={:.2}",
            radii[0], radii[1], radii[2], radii[3]
        )
    }
}

/// Compare `primitives` against a committed snapshot at
/// `crates/kui/tests/golden/<id>.txt`.
///
/// On first run (or with `KUI_UPDATE_GOLDEN=1` set), writes the snapshot to
/// disk so the developer can review and commit. On subsequent runs, panics
/// with a clear unified-style diff if the live signature has drifted.
///
/// `id` should be a stable, file-system-safe identifier — typically the
/// composite name plus the variant (`button_default`, `button_disabled`).
///
/// Pure helper: requires no GPU, no async runtime. Safe to call from
/// `#[test]` fns.
#[track_caller]
pub fn assert_primitives_snapshot(id: &str, primitives: &[Primitive]) {
    let live = primitive_signature(primitives);
    let path = golden_path(id);

    let update = std::env::var_os("KUI_UPDATE_GOLDEN").is_some();
    if update || !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create golden dir");
        }
        std::fs::write(&path, &live).expect("write golden snapshot");
        assert!(
            update,
            "Wrote new golden snapshot at {}; re-run the test to confirm",
            path.display(),
        );
        return;
    }

    let stored = std::fs::read_to_string(&path).expect("read golden snapshot");
    assert!(
        stored == live,
        "Golden snapshot drift for `{id}`.\n\
        Path: {}\n\
        Run with `KUI_UPDATE_GOLDEN=1` to refresh.\n\
        \n--- expected ---\n{stored}\n--- actual ---\n{live}",
        path.display(),
    );
}

fn golden_path(id: &str) -> std::path::PathBuf {
    let dir = std::env::var("CARGO_MANIFEST_DIR").map_or_else(
        |_| std::path::PathBuf::from("crates/kui"),
        std::path::PathBuf::from,
    );
    dir.join("tests").join("golden").join(format!("{id}.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Point, Rect, Size};
    use crate::style::{Color, Paint, Stroke};

    #[test]
    fn signature_for_filled_rect_is_stable() {
        let prim = Primitive::filled_rect(
            Rect::new(Point::new(10.0, 20.0), Size::new(100.0, 50.0)),
            Paint::Solid(Color::rgb(0xff, 0x00, 0x00)),
        );
        let sig = primitive_signature(&[prim]);
        assert!(sig.starts_with("rect [10.00,20.00 100.00x50.00]"));
        assert!(sig.contains("fill=#ff0000"));
        assert!(sig.contains("stroke=none"));
    }

    #[test]
    fn signature_includes_stroke_with_width() {
        let prim = Primitive::stroked_rect(
            Rect::new(Point::new(0.0, 0.0), Size::new(20.0, 20.0)),
            Stroke::new(Color::rgb(0x00, 0xff, 0x00), 2.0),
        );
        let sig = primitive_signature(&[prim]);
        assert!(sig.contains("stroke=#00ff00"));
        assert!(sig.contains("@2.00"));
    }

    #[test]
    fn signature_omits_indent_at_top_level() {
        let prim = Primitive::filled_rect(
            Rect::new(Point::new(0.0, 0.0), Size::new(1.0, 1.0)),
            Paint::Solid(Color::rgb(0, 0, 0)),
        );
        let sig = primitive_signature(&[prim]);
        assert!(sig.starts_with("rect"));
    }

    #[test]
    fn signature_indents_group_children() {
        let child = Primitive::filled_rect(
            Rect::new(Point::new(0.0, 0.0), Size::new(1.0, 1.0)),
            Paint::Solid(Color::rgb(0, 0, 0)),
        );
        let group = Primitive::group(vec![child]);
        let sig = primitive_signature(&[group]);
        // Two-space indent for one level of group nesting.
        assert!(sig.contains("\n  rect "));
    }

    #[test]
    fn signature_is_deterministic_across_calls() {
        let prim = Primitive::filled_rect(
            Rect::new(Point::new(1.234, 5.678), Size::new(9.012, 3.456)),
            Paint::Solid(Color::rgb(0x12, 0x34, 0x56)),
        );
        let a = primitive_signature(std::slice::from_ref(&prim));
        let b = primitive_signature(&[prim]);
        assert_eq!(a, b);
    }

    #[test]
    fn signature_floats_round_to_two_decimals() {
        let prim = Primitive::filled_rect(
            Rect::new(Point::new(1.234_567, 2.345_678), Size::new(3.0, 4.0)),
            Paint::Solid(Color::rgb(0, 0, 0)),
        );
        let sig = primitive_signature(&[prim]);
        // Should see 1.23 and 2.35 — not the original noisy decimals.
        assert!(sig.contains("1.23"));
        assert!(!sig.contains("1.234"));
        assert!(sig.contains("2.35"));
    }

    /// Audit J10a: every geometric arm must print WORLD-equivalent
    /// values. After the local-space migration, primitives store local
    /// bounds + a transform; a signature printing local bounds reports
    /// (0,0 WxH) for every transformed primitive and the goldens stop
    /// catching position regressions.
    #[test]
    fn signature_prints_world_space_for_transformed_primitives() {
        use crate::layout::Transform2D;
        use crate::style::Stroke;

        let transform = Transform2D::translate(100.0, 50.0).then(&Transform2D::scale(2.0, 2.0));

        let rect = Primitive::Rect(
            crate::render::RectPrimitive::new(Rect::new(
                Point::new(10.0, 10.0),
                Size::new(20.0, 20.0),
            ))
            .fill(Color::rgb(0, 0, 0))
            .stroke(Stroke::new(Color::rgb(255, 0, 0), 1.0))
            .transform(transform),
        );
        let sig = primitive_signature(&[rect]);
        let world =
            transform.transform_rect(Rect::new(Point::new(10.0, 10.0), Size::new(20.0, 20.0)));
        assert!(
            sig.contains(&format!(
                "[{:.2},{:.2} {:.2}x{:.2}]",
                world.origin.x, world.origin.y, world.size.width, world.size.height
            )),
            "rect must print world bounds, got: {sig}"
        );
        assert!(
            sig.contains("@2.00"),
            "stroke width must be scale-resolved (1.0 x scale 2.0), got: {sig}"
        );

        let line = Primitive::Line(
            crate::render::LinePrimitive::new(
                Point::new(0.0, 0.0),
                Point::new(10.0, 0.0),
                Stroke::new(Color::rgb(0, 0, 0), 1.0),
            )
            .transform(transform),
        );
        let sig = primitive_signature(&[line]);
        assert!(
            sig.contains("(100.00,50.00)->(120.00,50.00)"),
            "line must print world endpoints, got: {sig}"
        );
    }

    #[test]
    fn corners_collapsed_when_uniform() {
        use crate::CornerRadii;
        let prim = Primitive::Rect(
            crate::render::RectPrimitive::new(Rect::new(
                Point::new(0.0, 0.0),
                Size::new(10.0, 10.0),
            ))
            .fill(Color::rgb(0, 0, 0))
            .corner_radii(CornerRadii::all(4.0)),
        );
        let sig = primitive_signature(&[prim]);
        assert!(sig.contains("radii=4.00"));
        assert!(!sig.contains("tl="));
    }
}
