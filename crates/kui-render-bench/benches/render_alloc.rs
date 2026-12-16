//! The renderer's allocation rows for `cargo perfcheck`:
//! `render/quads_{static,tick,churn}/{1k,145k}/<backend>/{own,wgpu}`
//! (snapped flat quads; churn: 1 % of the segments change size class a
//! frame, their draw list patched in place) and
//! `render/quads_class_flip/145k/<backend>/{own,wgpu}` (a gradient roaming
//! over the 145,000 flat quads, a class flip each way a frame: the quad
//! split cuts a draw around it in place) and
//! `render/quads_churn_held/145k/<backend>/{own,wgpu}` (the churn with one
//! quad held a gradient, moved every 16 frames: the patch follows its
//! draw's pieces most frames),
//! `render/rrect_dense/<backend>/{own,wgpu}` (145,000 rounded quads) and
//! `render/lines_grid/<backend>/{own,wgpu}` (50,000 chart-grid lines),
//! both ticking: 100 single-record rewrites a frame, and the same two
//! drawn with `render` (only what changed since the last picture),
//! `render/{rrect_dense,lines_grid}_damaged/<backend>/{own,wgpu}`, and the
//! 2,000-row list recolouring one row on screen a frame with `render`, every
//! frame drawn in its damage rect, `render/list_2k_damaged_row/<backend>/{own,wgpu}`;
//! `render/list_2k_<phase>/<backend>/{own,wgpu}`, the 2,000-row list
//! scene's phases (`first`, `full_theme`, `full_scroll`, `resize`,
//! `tick`, `move`, `move_flat`, `reshape`); and
//! `render/list_flush_2k_<phase>/<backend>/{own,wgpu}`, the same list with
//! flush rows at scale 2, for the phases that compute footprints
//! and layers (`first`, `resize`, `reshape`); and
//! `render/glyphs_{static,tick}/<backend>/{own,wgpu}`, 2,000 labels of
//! eight glyphs on the root row (tick: 200 labels rewritten a frame); and
//! the two floors (F-320), `render/empty_full/<backend>/{own,wgpu}`, a
//! scene with no records drawn whole (a frame's fixed cost), and
//! `render/composite_only/<backend>/{own,wgpu}`, the 2,000-row list's
//! target composited onto a drawable with nothing drawn into it; and the
//! overlay-band effect scenes through the host's calls (WFX2 review B2),
//! `render/fx/{burst_1,budget_full,ambient_drift_4}/<backend>/{own,wgpu}`:
//! each frame a window's phases sampled at a planned time one 120 Hz
//! refresh on, the band stamped and published, the delta applied and
//! rendered, and the target and band composited. Their `own` rows count
//! the phases' allocations (untagged) with the renderer's own. Then the key
//! boards (F-580), `render/key_{hover,press}_{1k,10k}/<backend>/{own,wgpu}`:
//! 1,000 or 10,000 labelled keys in a scroll port, each frame a pointer
//! hovering the next key or pressing it (a key's runs onto a motion row and
//! another's back), drawn with `render`; their `own` rows count the
//! phases' allocations too, and they warm for two laps of the path. And
//! an open 40-row menu's hover step in the band,
//! `render/band_menu_40/<backend>/{own,wgpu}` (design 1.4 M2): each frame
//! the window's highlight step, the delta applied, the target skipped and
//! the band composited; its `own` row counts the window's allocations too,
//! and it warms for two laps of its path.
//!
//! Each row draws fenced frames (each after the last has completed, so
//! every write is in place and the counts repeat exactly) and prints one
//! `[alloc-totals]` record for its region over a fixed sample of them, each
//! frame with the wait before it, whose first poll retires the previous
//! frame inside wgpu. Criterion then times the frame's CPU work: the
//! completion check, apply, encode and submit, with the wait untimed. Wall time is advisory
//! (ADR-001); GPU time is the acceptance run's.
//!
//! The backend is in the name so rows never compare across backends. A run
//! on another route (`KUI_RENDER_UPLOAD=queue`) or without an adapter
//! panics rather than write rows under the wrong name.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use criterion::{Criterion, criterion_group, criterion_main};
use kui_perf_schema::AllocTotals;
use kui_render::regions::AllocRegion;
use kui_render::{DeviceOptions, DeviceShared, UploadRoute};
use kui_render_bench::acceptance::{Drawn, SceneRun};
use kui_render_bench::counters::{self, Counting, Snapshot as AllocSnapshot};
use kui_render_bench::scenes::composite::CompositeOnly;
use kui_render_bench::scenes::empty::EmptyScene;
use kui_render_bench::scenes::fx::{FxKind, FxTick};
use kui_render_bench::scenes::glyphs::{GlyphLabels, GlyphStyle};
use kui_render_bench::scenes::keys::{KeyScene, KeyStep, PATH};
use kui_render_bench::scenes::lines::LineGrid;
use kui_render_bench::scenes::list::{ListScene, ListSize, ListStyle};
use kui_render_bench::scenes::menu::BandMenu;
use kui_render_bench::scenes::quads::{GridSize, Phase, QuadGrid, QuadStyle};
use kui_render_bench::scenes::{MakeGrid, SceneGrid};

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// The backend the rows are named for.
const BACKEND: &str = if cfg!(target_os = "macos") {
    "metal"
} else {
    "primary"
};
/// Fenced frames before the sample.
const WARMUP_FRAMES: u32 = 8;
/// Fenced frames before a key board's sample: two laps of its path. Each
/// hover or press re-cuts the layering's groups, and a group's bounds tree
/// follows the group from cut to cut (F-813), growing only past the
/// largest that group has needed; after a lap every tree has seen its
/// group's largest, and a frame allocates nothing (the key boards read 46
/// to 58 allocations in the first lap, then none: the `keys` test). The
/// second lap is a margin.
const KEY_WARMUP_FRAMES: u32 = 2 * PATH as u32;
/// Fenced frames in the allocation sample.
const SAMPLE_FRAMES: u64 = 64;

fn shared() -> &'static Arc<DeviceShared> {
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    SHARED.get_or_init(|| {
        let shared = DeviceShared::new(&DeviceOptions::from_env()).unwrap_or_else(|error| {
            panic!("{error}: render_alloc writes no rows without an adapter")
        });
        let backend = format!("{:?}", shared.adapter_info().backend).to_lowercase();
        assert!(
            backend == BACKEND && shared.route() == UploadRoute::Mapped,
            "render_alloc rows are named for {BACKEND} on the mapped route; this device is \
             {backend} on {}",
            shared.route().name()
        );
        shared
    })
}

/// How a row samples: the fenced frames before its sample, and whether
/// its `own` region counts [`AllocRegion::None`] too (a scene whose frames
/// are a window's phases runs them untagged).
#[derive(Debug, Clone, Copy)]
struct Sampling {
    warmup: u32,
    untagged: bool,
}

/// A renderer scene's rows.
const SCENE: Sampling = Sampling {
    warmup: WARMUP_FRAMES,
    untagged: false,
};

/// A key board's rows ([`KEY_WARMUP_FRAMES`]).
const KEY_BOARD: Sampling = Sampling {
    warmup: KEY_WARMUP_FRAMES,
    untagged: true,
};

/// The region's counts over [`SAMPLE_FRAMES`] fenced frames of `phase`,
/// after `sampling`'s warm-up; drawn [`Drawn::InRects`], each of them must
/// be drawn in its rects.
fn sample(
    run: &mut SceneRun,
    phase: Phase,
    region: AllocRegion,
    drawn: Drawn,
    sampling: Sampling,
) -> AllocTotals {
    for _ in 0..sampling.warmup {
        run.wait();
        run.frame(phase);
    }
    // The sample covers the wait too: its first poll after the frame
    // completes retires that frame inside wgpu, which the product's own
    // completion check pays.
    let partial = run.partial_frames();
    let start = AllocSnapshot::now();
    for _ in 0..SAMPLE_FRAMES {
        run.wait();
        run.frame(phase);
    }
    let total = AllocSnapshot::now().since(start);
    if drawn == Drawn::InRects {
        assert_eq!(
            run.partial_frames() - partial,
            SAMPLE_FRAMES,
            "every sampled frame is drawn in its damaged rects"
        );
    }
    let counts = counts_in(&total, region, sampling.untagged);
    AllocTotals {
        iters: SAMPLE_FRAMES,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

/// `region`'s counts in `total`. With `untagged`, the `own` region counts
/// [`AllocRegion::None`] too: a scene whose frames are a window's phases
/// runs them untagged.
fn counts_in(total: &AllocSnapshot, region: AllocRegion, untagged: bool) -> counters::Totals {
    if untagged && region == AllocRegion::Own {
        counters::sum(total.region(AllocRegion::None), total.region(region))
    } else {
        total.region(region)
    }
}

/// One row: `id` (under `render/`) over `grid`'s `phase` in `region`,
/// drawn as `drawn` says.
fn row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    id: &str,
    grid: MakeGrid,
    phase: Phase,
    region: AllocRegion,
    drawn: Drawn,
) {
    counted_row(group, id, grid, phase, region, drawn, SCENE);
}

/// [`row`], sampled as `sampling` says.
fn counted_row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    id: &str,
    grid: MakeGrid,
    phase: Phase,
    region: AllocRegion,
    drawn: Drawn,
    sampling: Sampling,
) {
    let full_id = format!("render/{id}");
    // Made on the first call: listing the rows builds nothing.
    let mut run: Option<SceneRun> = None;
    group.bench_function(id, move |b| {
        let run = match &mut run {
            Some(run) => run,
            empty => {
                let mut run = SceneRun::with_grid(shared(), grid(), 0);
                run.set_damaged(drawn != Drawn::Whole);
                let totals = sample(&mut run, phase, region, drawn, sampling);
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&full_id, &totals)
                );
                empty.insert(run)
            }
        };
        b.iter_custom(|iters| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iters {
                run.wait();
                elapsed += run.frame(phase).cpu;
            }
            elapsed
        });
    });
}

/// One composite row: `id` (under `render/`) over [`CompositeOnly`]'s
/// frames in `region`, sampled and timed as [`row`] does a scene's.
fn composite_row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    id: &str,
    region: AllocRegion,
) {
    let full_id = format!("render/{id}");
    let mut run: Option<CompositeOnly> = None;
    group.bench_function(id, move |b| {
        let run = match &mut run {
            Some(run) => run,
            empty => {
                let mut run = CompositeOnly::new(shared());
                for _ in 0..WARMUP_FRAMES {
                    run.wait();
                    run.frame();
                }
                let start = AllocSnapshot::now();
                for _ in 0..SAMPLE_FRAMES {
                    run.wait();
                    run.frame();
                }
                let counts = AllocSnapshot::now().since(start).region(region);
                let totals = AllocTotals {
                    iters: SAMPLE_FRAMES,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&full_id, &totals)
                );
                empty.insert(run)
            }
        };
        b.iter_custom(|iters| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iters {
                run.wait();
                let start = std::time::Instant::now();
                run.frame();
                elapsed += start.elapsed();
            }
            elapsed
        });
    });
}

/// One effect row: `render/fx/<scene>/<backend>/<name>` over [`FxTick`]'s
/// frames of `kind`, sampled and timed as [`composite_row`] does. The `own`
/// row counts [`AllocRegion::None`] too: the window's phases run untagged.
fn fx_row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    kind: FxKind,
    region: AllocRegion,
    name: &str,
) {
    let scene = kind.name().trim_start_matches("fx/");
    let id = format!("fx/{scene}/{BACKEND}/{name}");
    let full_id = format!("render/{id}");
    let mut run: Option<FxTick> = None;
    group.bench_function(id, move |b| {
        let run = match &mut run {
            Some(run) => run,
            empty => {
                let mut run = FxTick::new(shared(), kind);
                for _ in 0..WARMUP_FRAMES {
                    run.wait();
                    run.frame();
                }
                let start = AllocSnapshot::now();
                for _ in 0..SAMPLE_FRAMES {
                    run.wait();
                    run.frame();
                }
                let total = AllocSnapshot::now().since(start);
                let counts = counts_in(&total, region, true);
                let totals = AllocTotals {
                    iters: SAMPLE_FRAMES,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&full_id, &totals)
                );
                empty.insert(run)
            }
        };
        b.iter_custom(|iters| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iters {
                run.wait();
                let start = std::time::Instant::now();
                run.frame();
                elapsed += start.elapsed();
            }
            elapsed
        });
    });
}

/// One menu row: `render/band_menu_<count>/<backend>/<name>` over
/// [`BandMenu`]'s hover steps, after two laps of its path (each lap the
/// rows the port shows, there and back), sampled and timed as
/// [`composite_row`] does. The `own` row counts [`AllocRegion::None`] too:
/// the window's phases run untagged.
fn menu_row(
    group: &mut criterion::BenchmarkGroup<'_, criterion::measurement::WallTime>,
    count: u32,
    region: AllocRegion,
    name: &str,
) {
    let id = format!("band_menu_{count}/{BACKEND}/{name}");
    let full_id = format!("render/{id}");
    let mut run: Option<BandMenu> = None;
    group.bench_function(id, move |b| {
        let run = match &mut run {
            Some(run) => run,
            empty => {
                let mut run = BandMenu::new(shared(), count);
                for _ in 0..4 * run.shown() {
                    run.wait();
                    run.frame();
                }
                let start = AllocSnapshot::now();
                for _ in 0..SAMPLE_FRAMES {
                    run.wait();
                    run.frame();
                }
                let total = AllocSnapshot::now().since(start);
                let counts = counts_in(&total, region, true);
                let totals = AllocTotals {
                    iters: SAMPLE_FRAMES,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&full_id, &totals)
                );
                empty.insert(run)
            }
        };
        b.iter_custom(|iters| {
            let mut elapsed = Duration::ZERO;
            for _ in 0..iters {
                run.wait();
                let start = std::time::Instant::now();
                run.frame();
                elapsed += start.elapsed();
            }
            elapsed
        });
    });
}

const REGIONS: [(AllocRegion, &str); 2] = [(AllocRegion::Own, "own"), (AllocRegion::Wgpu, "wgpu")];

fn render_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("render");
    let sizes: [(GridSize, MakeGrid); 2] = [
        (GridSize::K1, || Box::new(QuadGrid::new(GridSize::K1))),
        (GridSize::K145, || Box::new(QuadGrid::new(GridSize::K145))),
    ];
    for (size, grid) in sizes {
        for phase in [Phase::Static, Phase::Tick, Phase::Churn] {
            for (region, name) in REGIONS {
                let id = format!("quads_{}/{}/{BACKEND}/{name}", phase.name(), size.name());
                row(&mut group, &id, grid, phase, region, Drawn::Whole);
            }
        }
    }
    let (size, grid) = sizes[1];
    for phase in [Phase::ClassFlip, Phase::ChurnHeld] {
        for (region, name) in REGIONS {
            let id = format!("quads_{}/{}/{BACKEND}/{name}", phase.name(), size.name());
            row(&mut group, &id, grid, phase, region, Drawn::Whole);
        }
    }
    let ticking: [(&str, MakeGrid); 2] = [
        ("rrect_dense", || {
            Box::new(QuadGrid::with_style(GridSize::K145, QuadStyle::Rounded))
        }),
        ("lines_grid", || Box::new(LineGrid::new())),
    ];
    for (family, grid) in ticking {
        for (region, name) in REGIONS {
            let id = format!("{family}/{BACKEND}/{name}");
            row(&mut group, &id, grid, Phase::Tick, region, Drawn::Whole);
        }
    }
    let list: MakeGrid = || Box::new(ListScene::new(ListSize::Rows2k));
    for phase in ListScene::new(ListSize::Rows2k).phases() {
        for (region, name) in REGIONS {
            let id = format!("list_2k_{}/{BACKEND}/{name}", phase.name());
            row(&mut group, &id, list, *phase, region, Drawn::Whole);
        }
    }
    let flush: MakeGrid = || Box::new(ListScene::with_style(ListSize::Rows2k, ListStyle::FLUSH[0]));
    for phase in [Phase::First, Phase::Resize, Phase::Reshape] {
        for (region, name) in REGIONS {
            let id = format!("list_flush_2k_{}/{BACKEND}/{name}", phase.name());
            row(&mut group, &id, flush, phase, region, Drawn::Whole);
        }
    }
    for (family, grid) in ticking {
        for (region, name) in REGIONS {
            let id = format!("{family}_damaged/{BACKEND}/{name}");
            row(&mut group, &id, grid, Phase::Tick, region, Drawn::Damaged);
        }
    }
    for (region, name) in REGIONS {
        let id = format!("list_2k_damaged_row/{BACKEND}/{name}");
        row(
            &mut group,
            &id,
            list,
            Phase::TickRow,
            region,
            Drawn::InRects,
        );
    }
    let glyphs: MakeGrid = || Box::new(GlyphLabels::new(GlyphStyle::Glyphs));
    for phase in [Phase::Static, Phase::Tick] {
        for (region, name) in REGIONS {
            let id = format!("glyphs_{}/{BACKEND}/{name}", phase.name());
            row(&mut group, &id, glyphs, phase, region, Drawn::Whole);
        }
    }
    let empty: MakeGrid = || Box::new(EmptyScene::new());
    for (region, name) in REGIONS {
        let id = format!("empty_full/{BACKEND}/{name}");
        row(&mut group, &id, empty, Phase::Static, region, Drawn::Whole);
    }
    for (region, name) in REGIONS {
        composite_row(
            &mut group,
            &format!("composite_only/{BACKEND}/{name}"),
            region,
        );
    }
    for kind in FxKind::ALL {
        for (region, name) in REGIONS {
            fx_row(&mut group, kind, region, name);
        }
    }
    for (region, name) in REGIONS {
        menu_row(&mut group, 40, region, name);
    }
    let keys: [(&str, MakeGrid); 4] = [
        ("key_hover_1k", || {
            Box::new(KeyScene::new(KeyStep::Hover, 1_000))
        }),
        ("key_hover_10k", || {
            Box::new(KeyScene::new(KeyStep::Hover, 10_000))
        }),
        ("key_press_1k", || {
            Box::new(KeyScene::new(KeyStep::Press, 1_000))
        }),
        ("key_press_10k", || {
            Box::new(KeyScene::new(KeyStep::Press, 10_000))
        }),
    ];
    for (family, grid) in keys {
        for (region, name) in REGIONS {
            let id = format!("{family}/{BACKEND}/{name}");
            counted_row(
                &mut group,
                &id,
                grid,
                Phase::Tick,
                region,
                Drawn::InRects,
                KEY_BOARD,
            );
        }
    }
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = render_alloc
);
criterion_main!(benches);
