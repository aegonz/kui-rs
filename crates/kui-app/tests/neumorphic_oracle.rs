//! End-to-end GPU-vs-CPU `kui-oracle` proof for full-fidelity neumorphic
//! widgets (`R2a-n`): real `kui-widgets` Buttons and Surfaces under Soft
//! Rubber (`kui-theme-rubber::THEME`), including angled gradients with 1-LSB
//! IGN dither, blurred inset shadows (pressed cushions, disabled interlock, and
//! recessed bays), and `sigma == 0` 1 px specular bevel catchlights (raised &
//! float surfaces), verified across `1x`, `1.5x`, and `2x` device scales.

use image::RgbaImage;
use kui_app::testing::device;
use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::phase::{Config, Phases};
use kui_oracle::{Item, OracleTolerance, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, FrameDelta, PaletteEntry, QuadRec, QuadVariant, RowLocal,
    RowResolved, RowWrite, flags,
};
use kui_render::{Outcome, RetainedTarget, WindowConfig, WindowRenderer};
use kui_theme_rubber::THEME;
use kui_widgets::{Button, Component, Elevation, Finish, Ui};

#[derive(PartialEq)]
struct NeumorphicShowcase;

impl Component for NeumorphicShowcase {
    fn view(&self, ui: &mut Ui<'_>) {
        let key_box = SizedBox::fixed(Size::new(96.0, 34.0));
        ui.surface(Elevation::Base).show(|ui| {
            ui.padding(EdgeInsets::all(16.0)).show(|ui| {
                ui.column().gap(14.0).show(|ui| {
                    ui.row().gap(14.0).show(|ui| {
                        ui.sized(key_box).key(1).show(|ui| {
                            ui.add(Button::new(()).finish(Finish::Neutral));
                        });
                        ui.sized(key_box).key(2).show(|ui| {
                            ui.add(Button::new(()).finish(Finish::Primary));
                        });
                        ui.sized(key_box).key(3).show(|ui| {
                            ui.add(Button::new(()).finish(Finish::Neutral).enabled(false));
                        });
                    });
                    ui.surface(Elevation::Sunken).show(|ui| {
                        ui.sized(SizedBox::fixed(Size::new(280.0, 42.0)))
                            .show(|_| {});
                    });
                    ui.row().gap(16.0).show(|ui| {
                        ui.surface(Elevation::Raised).show(|ui| {
                            ui.sized(SizedBox::fixed(Size::new(124.0, 44.0)))
                                .show(|_| {});
                        });
                        ui.surface(Elevation::Float).show(|ui| {
                            ui.sized(SizedBox::fixed(Size::new(124.0, 44.0)))
                                .show(|_| {});
                        });
                    });
                });
            });
        });
    }
}

fn compose(outer: [[f32; 2]; 3], inner: [[f32; 2]; 3]) -> [[f32; 2]; 3] {
    let apply = |v: [f32; 2]| {
        [
            outer[0][0] * v[0] + outer[1][0] * v[1],
            outer[0][1] * v[0] + outer[1][1] * v[1],
        ]
    };
    let t = apply(inner[2]);
    [
        apply(inner[0]),
        apply(inner[1]),
        [t[0] + outer[2][0], t[1] + outer[2][1]],
    ]
}

fn resolve_rows(writes: &[RowWrite]) -> Vec<RowResolved> {
    let len = writes
        .iter()
        .map(|w| w.id.index() as usize + 1)
        .max()
        .unwrap_or(0);
    let mut local = vec![None; len];
    for w in writes {
        local[w.id.index() as usize] = Some(w.row);
    }
    let mut out: Vec<Option<RowResolved>> = vec![None; len];
    fn get(i: usize, local: &[Option<RowLocal>], out: &mut [Option<RowResolved>]) -> RowResolved {
        if let Some(done) = out[i] {
            return done;
        }
        let row = local[i].expect("every referenced row is written");
        let affine = match row.parent() {
            None => row.affine,
            Some(parent) => compose(get(parent.get() as usize, local, out).affine, row.affine),
        };
        let resolved = RowResolved::new(
            affine,
            row.opacity,
            RowLocal::NO_CLIP,
            RowResolved::UNCLIPPED_BOX,
        );
        out[i] = Some(resolved);
        resolved
    }
    (0..len)
        .map(|i| {
            if local[i].is_some() {
                get(i, &local, &mut out)
            } else {
                RowResolved::IDENTITY
            }
        })
        .collect()
}

#[test]
fn full_fidelity_rubber_widgets_match_gpu_against_oracle_at_three_scales() {
    let shared = device();
    for scale in [1.0_f32, 1.5, 2.0] {
        let width = (360.0 * scale).round() as u32;
        let height = (240.0 * scale).round() as u32;

        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(width, height, scale);
        let themes = THEME.install(&mut unrooted.lease());
        let mut phases = unrooted.root(themes.root(NeumorphicShowcase));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: 256 << 10,
            segments: 256,
            runs: 512,
            edits: 256,
            ids: 256,
        });
        assert!(phases.frame(true, &mut delta).shown);
        assert_eq!(phases.paint_stats().over_reserve, 0);
        assert_eq!(phases.paint_stats().chunk_moves, 0);

        // Render via real Metal GPU (`WindowRenderer`).
        let mut renderer = WindowRenderer::new(
            &shared,
            WindowConfig {
                max_quads: 1_024,
                max_rows: 128,
                max_segments: 256,
                max_runs: 512,
                scale,
                ..WindowConfig::default()
            },
        );
        let target = RetainedTarget::new(&shared, width, height);
        assert!(!renderer.apply(&delta).resync_requested);
        let report = renderer.render(&target);
        assert_eq!(report.outcome, Outcome::Full);

        let mut rgba = target.read_pixels(&shared);
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let gpu_rgba = RgbaImage::from_raw(width, height, rgba).expect("target size");

        // Render the exact same FrameDelta through independent CPU `kui-oracle`.
        let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
        for write in delta.palette_writes() {
            let entries = delta.palette_entries(write);
            let first = write.first as usize;
            palette[first..first + entries.len()].copy_from_slice(entries);
        }
        let rows = resolve_rows(delta.rows());
        let mut segs: Vec<_> = delta.segments().iter().collect();
        segs.sort_by_key(|w| (w.layer as u8, w.order_key));
        let mut items = Vec::new();
        let mut has_gradient = false;
        let mut has_blurred_inset = false;
        let mut has_bevel_inset = false;
        for w in segs {
            for r in delta.runs_of(w) {
                if let Some(quads) = delta.run_records::<QuadRec>(r) {
                    for &q in quads {
                        assert_eq!(
                            q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                            0,
                            "zero literal colours allowed in themed widgets: {q:?}"
                        );
                        if q.is_gradient() {
                            has_gradient = true;
                        }
                        if q.variant() == Some(QuadVariant::InsetShadow) {
                            if q.shadow_params().0 > 0.0 {
                                has_blurred_inset = true;
                            } else {
                                has_bevel_inset = true;
                            }
                        }
                        items.push(Item::Quad(q));
                    }
                }
            }
        }
        assert!(has_gradient, "{scale}x: scene must emit gradient faces");
        assert!(
            has_blurred_inset,
            "{scale}x: scene must emit blurred inset shadows"
        );
        assert!(
            has_bevel_inset,
            "{scale}x: scene must emit sigma == 0 bevel catchlights"
        );

        let oracle = kui_oracle::render(
            &Scene {
                width,
                height,
                clear: [0.0; 4],
                palette: &palette,
                rows: &rows,
                dashes: &DashEntry::default_table(),
            },
            &items,
        );
        let cmp = oracle.compare(&gpu_rgba, OracleTolerance::SDF_EDGES);
        assert!(
            cmp.passed,
            "full-fidelity Soft Rubber GPU vs CPU oracle mismatch at {scale}x: {cmp}"
        );
    }
}
