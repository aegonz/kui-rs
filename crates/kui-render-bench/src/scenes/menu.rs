//! An open menu in the overlay band (design 1.4 §10, M2 and M5).
//!
//! `render/band_menu_40` in the timing check, and `composite/band_menu_40`
//! and `composite/band_menu_200` in the `--scene` registry, their
//! composite pass timed, for the GPU read against `composite/list_2k/pass`.
//!
//! The window is kui-widgets' menu load
//! ([`kui_widgets::menu::ab::MenuHoverLoad`]: a menu of 40 or 200 rows,
//! labels in IBM Plex Sans, open over a small page) on the bench's target
//! at its scale, recorded by its own phases and drawn by kui-render. The
//! open menu is a pop-up, so its segments draw in the overlay band, every
//! frame, over the retained target; rows outside its port are cut. Each
//! frame is one hover step:
//!
//! - the pointer moves to the next row the port shows, there and back, and
//!   the window's frame runs: the highlight's Props alone, one row write,
//!   no segment (the load asserts it);
//! - the renderer applies it and skips the retained target
//!   (`IdenticalComposite`, asserted, with the band's composite owed);
//! - the composite puts the target and the band on the drawable, the
//!   frame is submitted, and the band submission noted.
//!
//! So a frame counts the window's hover step as well as the renderer's
//! part: about 5,000 of its instructions are the window's
//! (`widgets/menu_hover_40`).

use std::sync::Arc;
use std::time::Duration;

use kui_records::{FrameDelta, GlyphKeyBits, KindId, SlotFormat};
use kui_render::{
    DeviceOptions, DeviceShared, GlyphRaster, Outcome, RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_text::{FontLibrary, GlyphKey, GlyphRasterizer, RasterImage};
use kui_widgets::menu::ab::MenuHoverLoad;

use super::quads::{SCALE, TARGET};
use crate::counters::Region;
use crate::gpu::OpenError;
use crate::harness::{FrameCx, OpenCx, Scene, SceneEntry};

pub static SCENES: &[SceneEntry] = &[
    SceneEntry {
        name: "composite/band_menu_40",
        about: "a 40-row menu open in the overlay band over a small page, one hover step a frame (the highlight's one row write): the composite of the target and the menu's band, its pass timed (design 1.4 M5)",
        open: |cx| open(cx, 40),
    },
    SceneEntry {
        name: "composite/band_menu_200",
        about: "composite/band_menu_40 with 200 rows, those outside the port cut (design 1.4 Q3, M5)",
        open: |cx| open(cx, 200),
    },
];

fn open(cx: &OpenCx, count: u32) -> Result<Box<dyn Scene>, OpenError> {
    let (retained, drawable) = (cx.retained, cx.drawable);
    if (retained.width, retained.height) != TARGET
        || (drawable.width, drawable.height) != TARGET
        || retained.format != RetainedTarget::FORMAT
        || drawable.format != RetainedTarget::FORMAT
    {
        return Err(OpenError::Other(format!(
            "the menu scenes draw kui-render's retained target at {} x {} onto a drawable of the \
             same size, both {:?}",
            TARGET.0,
            TARGET.1,
            RetainedTarget::FORMAT
        )));
    }
    let shared = DeviceShared::new(&DeviceOptions::from_env())
        .map_err(|error| OpenError::NoAdapter(error.to_string()))?;
    Ok(Box::new(MenuScene(BandMenu::new(&shared, count))))
}

struct MenuScene(BandMenu);

impl Scene for MenuScene {
    fn passes(&self) -> &'static [&'static str] {
        &["composite"]
    }

    fn device(&self) -> &wgpu::Device {
        self.0.shared.device()
    }

    fn queue(&self) -> &wgpu::Queue {
        self.0.shared.queue()
    }

    fn drawn_format(&self) -> Option<wgpu::TextureFormat> {
        Some(RetainedTarget::FORMAT)
    }

    fn submits_itself(&self) -> bool {
        true
    }

    fn frame(&mut self, cx: &mut FrameCx<'_>) {
        self.0.tick(Some(cx));
    }
}

/// An open menu's hover steps, drawn (the module docs).
pub struct BandMenu {
    shared: Arc<DeviceShared>,
    load: MenuHoverLoad,
    window: WindowRenderer,
    target: RetainedTarget,
    drawable: wgpu::Texture,
    last: Option<wgpu::SubmissionIndex>,
}

impl BandMenu {
    /// A menu of `count` rows open in a window of the bench's target on
    /// `shared`, its labels' glyphs on the device, its first frame drawn
    /// and completed.
    ///
    /// # Panics
    ///
    /// When the window's FULL frame is not drawn whole, or the menu draws
    /// no glyph.
    #[must_use]
    pub fn new(shared: &Arc<DeviceShared>, count: u32) -> Self {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let load = MenuHoverLoad::with_view(count, Arc::clone(&fonts), (TARGET.0, TARGET.1, SCALE));
        let full = load.full();
        let glyphs = records(&full, KindId::Glyph);
        assert!(glyphs > 0, "the menu's labels draw glyphs");
        let config = WindowConfig {
            max_quads: (2 * records(&full, KindId::Quad) as u32 + 256).next_power_of_two(),
            max_lines: (2 * records(&full, KindId::Line) as u32 + 256).next_power_of_two(),
            max_glyphs: (2 * glyphs as u32).next_power_of_two(),
            max_rows: (2 * full.rows().len() as u32 + 256).next_power_of_two(),
            max_segments: (2 * full.segments().len() as u32 + 256).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        };
        let mut window = WindowRenderer::new(shared, config);
        fill_glyphs(shared, &fonts, &full);
        let target = RetainedTarget::new(shared, TARGET.0, TARGET.1);
        window.apply(&full);
        assert_eq!(window.render(&target).outcome, Outcome::Full);
        while !window.poll_completion() {
            std::thread::yield_now();
        }
        let drawable = shared.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("menu scene drawable"),
            size: wgpu::Extent3d {
                width: TARGET.0,
                height: TARGET.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: RetainedTarget::FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        Self {
            shared: Arc::clone(shared),
            load,
            window,
            target,
            drawable,
            last: None,
        }
    }

    /// The rows the pointer moves over: those the menu's port shows whole.
    #[must_use]
    pub fn shown(&self) -> usize {
        self.load.shown()
    }

    /// One hover step, drawn: the window's frame, apply and render (the
    /// target skipped), the composite, the submit.
    ///
    /// # Panics
    ///
    /// When the window's frame did other work than the highlight's step, or
    /// the renderer drew the retained target or owed no band composite.
    pub fn frame(&mut self) {
        self.tick(None);
    }

    /// [`Self::frame`], its composite timed and its submit bracketed by
    /// `cx` when the harness runs it.
    fn tick(&mut self, mut cx: Option<&mut FrameCx<'_>>) {
        let _ = self.load.frame();
        self.window.apply(self.load.delta());
        let report = self.window.render(&self.target);
        assert_eq!(
            report.outcome,
            Outcome::IdenticalComposite,
            "a menu's hover step skips the retained target"
        );
        assert!(
            self.window.has_band_work(),
            "a menu's hover step owes the band's composite"
        );
        let mut encoder = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("band menu"),
                })
        };
        let timestamps = cx.as_deref().and_then(|cx| cx.timestamps(0));
        self.window
            .composite_timed(&mut encoder, &self.target, &self.drawable, timestamps);
        let commands = {
            let _wgpu = Region::Wgpu.enter();
            encoder.finish()
        };
        if let Some(cx) = cx.as_deref_mut() {
            cx.mark("encode");
            cx.before_submit();
        }
        let index = {
            let _wgpu = Region::Wgpu.enter();
            self.shared
                .submit(commands)
                .expect("a bench frame is submitted (wgpu submits nothing on a lost device)")
        };
        if let Some(cx) = cx {
            cx.after_submit(index.clone());
        }
        assert!(self.window.note_band_submission(index.clone()));
        self.last = Some(index);
    }

    /// Blocks until the last frame's submission completes.
    ///
    /// # Panics
    ///
    /// When it does not complete in 10 s, or the device was lost.
    pub fn wait(&mut self) {
        let _wgpu = Region::Wgpu.enter();
        if let Some(index) = self.last.take() {
            self.shared
                .wait(&index, Duration::from_secs(10))
                .unwrap_or_else(|error| panic!("a band menu frame did not complete: {error}"));
            assert!(
                !self.shared.is_lost(),
                "a band menu frame completed on a lost device"
            );
        }
    }
}

/// The records of kind `kind` in `delta`'s segments.
fn records(delta: &FrameDelta, kind: KindId) -> usize {
    delta
        .segments()
        .iter()
        .flat_map(|write| delta.runs_of(write))
        .filter(|run| run.kind == kind)
        .map(|run| run.count as usize)
        .sum()
}

/// Raster each glyph `delta` assigns a slot to from `fonts`, onto
/// `shared`'s glyph heap.
fn fill_glyphs(shared: &DeviceShared, fonts: &FontLibrary, delta: &FrameDelta) {
    let mut faces = fonts.raster_faces();
    let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    for assign in delta.slot_assignments() {
        let key = GlyphKey::from_bits(assign.key.words()).expect("a kui-text glyph key");
        let drawn = faces
            .rasterize(key, &mut rasterizer, &mut image)
            .expect("the bundled face");
        let ([w, h], [x, y]) = (image.size(), image.offset());
        if !drawn || w == 0 || h == 0 {
            continue;
        }
        assert!(!image.is_color(), "the bundled face draws coverage only");
        let raster = GlyphRaster {
            size: [
                u16::try_from(w).expect("a glyph's width"),
                u16::try_from(h).expect("a glyph's height"),
            ],
            bearing: [
                i16::try_from(x).expect("a glyph's bearing"),
                i16::try_from(y).expect("a glyph's bearing"),
            ],
            format: SlotFormat::Coverage,
            pixels: image.pixels(),
        };
        let key: GlyphKeyBits = assign.key;
        shared
            .fill_glyph(key, &raster)
            .expect("the glyph heap holds the menu's glyphs");
    }
}
