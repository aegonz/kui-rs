//! The offscreen driver frees, inside each measured frame, what the frame
//! allocated: for a static scene the per-frame allocation and deallocation
//! totals balance.
//!
//! The frame's rendered image is the largest allocation. Freeing it after
//! the frame's closing allocation snapshot undercounted `dealloc_bytes` by
//! one image per frame, which read as memory retained every frame.
//!
//! This binary installs the counting allocator (as the harness binary does)
//! and holds a single test, so no other test thread allocates while the
//! process-global counters are read.

use std::sync::Arc;

use kui::CanvasView;
use kui::component::AnyView;
use kui::layout::Rect;
use kui::style::Color;
use kui_perf_harness::{Scene, run_offscreen};

#[global_allocator]
static ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

const SIDE: u64 = 512;
const FRAMES: u64 = 16;

/// One filled rectangle that never changes.
struct StaticScene;

impl Scene for StaticScene {
    fn name(&self) -> &'static str {
        "static"
    }

    fn size(&self) -> (f32, f32) {
        (SIDE as f32, SIDE as f32)
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        Box::new(CanvasView::new(|ctx, size| {
            ctx.fill_rect(
                Rect::from_xywh(0.0, 0.0, size.width, size.height),
                Color::rgb(0x12, 0x18, 0x22),
            );
        }))
    }
}

#[test]
fn a_static_scene_frees_each_frames_allocations_within_the_frame() {
    let samples = run_offscreen(Arc::new(StaticScene), FRAMES);
    assert_eq!(samples.len() as u64, FRAMES);
    let image_bytes = SIDE * SIDE * 4;
    for sample in &samples {
        assert!(
            sample.alloc_bytes >= image_bytes,
            "frame {}: the rendered image is allocated inside the frame ({} bytes)",
            sample.frame,
            sample.alloc_bytes
        );
        assert_eq!(
            (sample.allocs, sample.alloc_bytes),
            (sample.deallocs, sample.dealloc_bytes),
            "frame {}: allocations and deallocations balance within the frame",
            sample.frame
        );
    }
}
