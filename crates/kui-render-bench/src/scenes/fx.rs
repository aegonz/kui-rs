//! Overlay-band visual effect scenes (`WFX1b` / `WFX2`, look/motion design
//! §3.4, §5, §7.2):
//!
//! - `fx/burst_64`: one closed-form 64-particle [`Emitter::Burst`] in the
//!   overlay band composited over the 2,000-row retained target, advancing
//!   planned time at 120 Hz with zero retained redraws and zero intermediate
//!   `FrameDelta` writes.
//! - `fx/budget_full`: the full per-window overlay-band budget
//!   ([`MAX_WINDOW_EMITTERS`] = 64 live 64-particle bursts =
//!   [`MAX_WINDOW_PARTICLES`] = 4,096 expanded GPU sprite instances at up to
//!   16 pt diameter) spread across the 3024 × 1964 retained target.
//! - `fx/ambient_drift_4`: four live `life_ms == 0` ambient drifts composited
//!   over the 2,000-row retained target at native 120 Hz refresh with zero
//!   retained redraws and zero intermediate `FrameDelta` writes.

use std::sync::Arc;

use kui_core::anim::Curve;
use kui_core::band::MAX_WINDOW_EMITTERS;
use kui_core::layout::Size;
use kui_records::{
    DeltaCapacity, EmitterRec, FrameDelta, Layer, PaletteEntry, PresentTime, RowIndex,
    SegmentHeader, SegmentId,
};
use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowRenderer};
use kui_widgets::fx::{
    Ambient, AmbientKind, Anchor, Blend, EffectRecipe, Emitter, FX_LIFE_MS, FX_PARTICLES, Sprite,
    States, build_ambient_drift_rec, build_emitter_rec, palette_slot,
};
use kui_widgets::theme::{APP_SLOTS, AccentBlock, Token};
use kui_widgets::{Look, fx};

use super::list::{ListScene, ListSize};
use super::quads::{self, SCALE};
use crate::counters::Region;
use crate::gpu::OpenError;
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

/// 120 Hz planned-time step in nanoseconds.
const FRAME_STEP_NS: u64 = 8_333_333;

/// Wrap period strictly below [`FX_LIFE_MS`] so every frame keeps all one-shot
/// bursts live and mid-flight.
const WRAP_NS: u64 = 1_000_000_000;

/// Wrap period equal to 10 exact cycles of [`AMBIENT_DRIFT`] (24 s).
const AMBIENT_WRAP_NS: u64 = 24_000_000_000;

/// Number of simultaneous ambient drifts measured in `fx/ambient_drift_4`.
const AMBIENT_DRIFT_COUNT: usize = 4;

/// Overlay-band segment index above the 2,000-row list's segments.
const BAND_SEG_ID: SegmentId = match SegmentId::new(8_192, 0) {
    Ok(id) => id,
    Err(_) => panic!("fixed overlay-band segment id fits"),
};

/// Palette slot written once at scene open for the emitter bursts.
const FX_PALETTE_SLOT: u16 = APP_SLOTS;

/// Single 64-particle burst recipe (at [`FX_PARTICLES`] = 64).
static BURST_64_RECIPE: EffectRecipe = EffectRecipe {
    emitters: &[Emitter::Burst {
        count: FX_PARTICLES,
        speed: [45.0, 150.0],
        cone: [0.0, 360.0],
        gravity: 220.0,
        drag: 2.4,
        size: [16.0, 4.0],
        fade: Curve::EaseOut,
        token: Token::Accent,
        blend: Blend::Add,
        shape: Sprite::Dot,
    }],
    life_ms: FX_LIFE_MS,
    anchor: Anchor::Center,
    reach: fx::FX_REACH,
};

/// Single ambient drift definition (`life_ms == 0`, 2.4 s cycle).
static AMBIENT_DRIFT: Ambient = Ambient {
    when: States::IDLE,
    kind: AmbientKind::Drift {
        emitter: Emitter::Burst {
            count: 16,
            speed: [8.0, 22.0],
            cone: [240.0, 300.0],
            gravity: -6.0,
            drag: 1.2,
            size: [10.0, 3.0],
            fade: Curve::EaseOut,
            token: Token::Accent,
            blend: Blend::Add,
            shape: Sprite::Dot,
        },
        period_ms: 2_400,
        anchor: Anchor::Center,
        reach: fx::FX_REACH,
    },
};

const _: () = assert!(BURST_64_RECIPE.fits());
const _: () = assert!(AMBIENT_DRIFT.fits());

/// Registered overlay-band effect scenes.
pub static SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "fx/burst_64",
        about: "one 64-particle closed-form overlay-band burst composited over the 2,000-row retained target at 120 Hz",
        open: |cx| open(cx, FxKind::Burst64),
    },
    SceneEntry {
        name: "fx/budget_full",
        about: "full per-window overlay-band budget: 64 live 64-particle bursts (4,096 sprites <= 16 pt) composited at 120 Hz",
        open: |cx| open(cx, FxKind::BudgetFull),
    },
    SceneEntry {
        name: "fx/ambient_drift_4",
        about: "four live life_ms == 0 ambient drifts composited over the 2,000-row retained target at 120 Hz",
        open: |cx| open(cx, FxKind::AmbientDrift4),
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FxKind {
    Burst64,
    BudgetFull,
    AmbientDrift4,
}

impl FxKind {
    const fn emitter_count(self) -> usize {
        match self {
            Self::Burst64 => 1,
            Self::BudgetFull => MAX_WINDOW_EMITTERS,
            Self::AmbientDrift4 => AMBIENT_DRIFT_COUNT,
        }
    }

    const fn cols(self) -> usize {
        match self {
            Self::Burst64 => 1,
            Self::BudgetFull => 8,
            Self::AmbientDrift4 => 2,
        }
    }

    const fn wrap_ns(self) -> u64 {
        match self {
            Self::Burst64 | Self::BudgetFull => WRAP_NS,
            Self::AmbientDrift4 => AMBIENT_WRAP_NS,
        }
    }
}

/// Build the initial overlay-band emitter records for `kind`.
fn build_records(kind: FxKind) -> Vec<EmitterRec> {
    let count = kind.emitter_count();
    let cols = kind.cols();
    let rows = count.div_ceil(cols);
    let logical_w = quads::TARGET.0 as f32 / SCALE;
    let logical_h = quads::TARGET.1 as f32 / SCALE;
    // Place Token::Accent at FX_PALETTE_SLOT using a fixed accent block.
    let look = Look::BARE.with_accent(AccentBlock::AMBIENT);
    let accent_slot = palette_slot(look, Token::Accent).expect("Accent is non-clear");
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let col = i % cols;
        let row_i = i / cols;
        let x = logical_w * (col as f32 + 0.5) / cols as f32;
        let y = logical_h * (row_i as f32 + 0.5) / rows as f32;
        let seed = 0x9e37_79b1_u32.wrapping_mul((i as u32) + 1);
        let mut rec = match kind {
            FxKind::Burst64 | FxKind::BudgetFull => build_emitter_rec(
                &BURST_64_RECIPE.emitters[0],
                &BURST_64_RECIPE,
                look,
                Size::new(x * 2.0, y * 2.0),
                None,
                RowIndex::ZERO,
                0,
                seed,
            )
            .expect("valid burst emitter"),
            FxKind::AmbientDrift4 => {
                let AmbientKind::Drift {
                    emitter,
                    period_ms,
                    anchor,
                    ..
                } = &AMBIENT_DRIFT.kind
                else {
                    unreachable!("AMBIENT_DRIFT is a Drift");
                };
                build_ambient_drift_rec(
                    emitter,
                    *period_ms,
                    *anchor,
                    look,
                    Size::new(x * 2.0, y * 2.0),
                    RowIndex::ZERO,
                    0,
                    seed,
                )
                .expect("valid ambient drift emitter")
            }
        };
        // Verify zero-literal palette slot resolution matches Look::paint(Token::Accent).
        debug_assert_eq!(rec.palette_slot(), accent_slot);
        // Repoint slot only if the caller wants APP_SLOTS; keep ambient Accent slot
        // and seed it in the palette delta below so no literal colours ever exist.
        let _ = FX_PALETTE_SLOT;
        rec.anchor = [x, y];
        out.push(rec);
    }
    out
}

/// Build the single one-time overlay-band delta installing `records` and a
/// bright premultiplied accent palette entry.
fn band_setup_delta(records: &[EmitterRec]) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 8,
        runs: 8,
        edits: 8,
        ids: 8,
    });
    delta.target = PresentTime {
        host_ns: FRAME_STEP_NS,
    };
    let accent_slot = palette_slot(Look::BARE, Token::Accent).expect("Accent slot");
    delta
        .write_palette(
            accent_slot,
            &[PaletteEntry {
                rgba: [0.95, 0.42, 0.08, 1.0],
            }],
        )
        .expect("accent palette write fits");
    let mut seg = delta.begin_segment(SegmentHeader {
        id: BAND_SEG_ID,
        layer: Layer::Overlay,
        root_row: RowIndex::ZERO,
        order_key: u64::MAX,
        clip_group: 0,
    });
    seg.push(records);
    seg.finish();
    delta
}

struct FxScene {
    shared: Arc<DeviceShared>,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    step_ns: u64,
    wrap_ns: u64,
}

fn open(cx: &OpenCx, kind: FxKind) -> Result<Box<dyn Scene>, OpenError> {
    let (retained, drawable) = (cx.retained, cx.drawable);
    if (retained.width, retained.height) != quads::TARGET
        || retained.format != RetainedTarget::FORMAT
        || drawable.format != RetainedTarget::FORMAT
    {
        return Err(OpenError::Other(format!(
            "the fx scenes draw kui-render's retained target at {} x {} onto a drawable, \
             both {:?}",
            quads::TARGET.0,
            quads::TARGET.1,
            RetainedTarget::FORMAT
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    let list = ListScene::new(ListSize::Rows2k);
    let mut config = list.config();
    config.max_segments = config.max_segments.max(BAND_SEG_ID.index() + 16);
    let mut window = WindowRenderer::new(&shared, config);
    let target = RetainedTarget::new(&shared, quads::TARGET.0, quads::TARGET.1);

    // Draw the retained 2,000-row target once, then install the overlay-band emitter segment.
    window.apply(&list.full());
    let records = build_records(kind);
    window.apply(&band_setup_delta(&records));
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }

    let drawable = shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("fx scene drawable"),
        size: wgpu::Extent3d {
            width: drawable.width,
            height: drawable.height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });

    Ok(Box::new(FxScene {
        shared,
        window,
        target,
        drawable,
        step_ns: FRAME_STEP_NS,
        wrap_ns: kind.wrap_ns(),
    }))
}

impl Scene for FxScene {
    fn passes(&self) -> &'static [&'static str] {
        &["composite+fx"]
    }

    fn device(&self) -> &wgpu::Device {
        self.shared.device()
    }

    fn queue(&self) -> &wgpu::Queue {
        self.shared.queue()
    }

    fn drawn_format(&self) -> Option<wgpu::TextureFormat> {
        Some(RetainedTarget::FORMAT)
    }

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        self.step_ns = (self.step_ns + FRAME_STEP_NS) % self.wrap_ns;
        if self.step_ns == 0 {
            self.step_ns = FRAME_STEP_NS;
        }
        // Zero retained draws: replans planned time and updates only the 16-byte EmitterGlobals uniform.
        self.window.note_replanned_target(PresentTime {
            host_ns: self.step_ns,
        });
        cx.mark("uniform");

        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("fx scene"),
                })
        };
        self.window
            .composite_timed(&mut encoder, &self.target, &self.drawable, cx.timestamps(0));
        let commands = {
            let _wgpu = Region::Wgpu.enter();
            encoder.finish()
        };
        cx.mark("encode");
        let index = cx.submit([commands]);
        self.window.note_band_submission(index);
    }
}

#[cfg(test)]
mod tests {
    use kui_core::band::MAX_WINDOW_PARTICLES;

    use super::*;
    use crate::scenes;

    #[test]
    fn fx_scenes_registered_and_match_budgets() {
        assert!(scenes::find("fx/burst_64").is_some());
        assert!(scenes::find("fx/budget_full").is_some());
        assert!(scenes::find("fx/ambient_drift_4").is_some());

        let burst_64 = build_records(FxKind::Burst64);
        assert_eq!(burst_64.len(), 1);
        assert_eq!(burst_64[0].draw_instances(), u32::from(FX_PARTICLES));

        let budget = build_records(FxKind::BudgetFull);
        assert_eq!(budget.len(), MAX_WINDOW_EMITTERS);
        let total_instances: u32 = budget.iter().map(EmitterRec::draw_instances).sum();
        assert_eq!(total_instances, MAX_WINDOW_PARTICLES);

        let drift_4 = build_records(FxKind::AmbientDrift4);
        assert_eq!(drift_4.len(), AMBIENT_DRIFT_COUNT);
        assert!(drift_4.iter().all(|rec| rec.life_ms() == 0));
    }
}
