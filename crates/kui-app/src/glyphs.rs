//! Glyph rasters for a window's text: kui-text's raster faces as
//! kui-render's raster worker's source, the worker's thread, and the
//! window's wiring.
//!
//! - **The source** ([`TextSource`]): a key's words go back to kui-text's
//!   [`GlyphKey`], which the library's [`RasterFaces`] rasters on the
//!   worker's thread. Coverage is copied into the worker's scratch; a
//!   colour glyph, a face the table does not hold and a raster past what a
//!   raster holds are refused as kui-render's [`Raster`] names them.
//! - **The worker** ([`GlyphWorker::start`]): one `kui-raster` thread per
//!   device, at user-interactive QoS (a frame may wait on it), started as
//!   the window opens and stopped as it closes. No frame rasters.
//! - **Prewarm**: the engine's prewarm keys at the window's first scale go
//!   to the worker's low queue as the window opens, before its UI thread
//!   starts ([`prewarm`]).
//! - **The window** ([`wire`]): the renderer's scale, and its glyph waker:
//!   a Paint wake, whose frame lands the rasters that came after their
//!   frame stopped waiting (the landing branch of `CoreWindow`'s frame).

use std::sync::Arc;

use kui_core::phase::Phases;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_records::GlyphKeyBits;
use kui_render::{DeviceShared, Raster, RasterOut, RasterSource, RasterStop};
use kui_text::{FontLibrary, GlyphKey, GlyphRasterizer, RasterFaces, RasterImage};

use crate::drawing::Drawing;

/// kui-text's rasters for the worker: one library's faces, a rasterizer
/// and its image, all kept warm across keys.
pub(crate) struct TextSource {
    faces: RasterFaces,
    rasterizer: GlyphRasterizer,
    image: RasterImage,
}

impl TextSource {
    /// The rasters of `fonts`' keys (and of the tables it grew from).
    pub(crate) fn new(fonts: &FontLibrary) -> Self {
        Self {
            faces: fonts.raster_faces(),
            rasterizer: GlyphRasterizer::new(),
            image: RasterImage::new(),
        }
    }
}

impl RasterSource for TextSource {
    fn rasterize(&mut self, key: GlyphKeyBits, out: &mut RasterOut) -> Raster {
        let Some(key) = GlyphKey::from_bits(key.words()) else {
            return Raster::UnknownFace;
        };
        match self
            .faces
            .rasterize(key, &mut self.rasterizer, &mut self.image)
        {
            Err(_) => Raster::UnknownFace,
            Ok(false) => Raster::Empty,
            Ok(true) if self.image.is_color() => Raster::Color,
            Ok(true) => {
                let ([w, h], [x, y]) = (self.image.size(), self.image.offset());
                if w == 0 || h == 0 {
                    return Raster::Empty;
                }
                let (Ok(w), Ok(h), Ok(x), Ok(y)) = (
                    u16::try_from(w),
                    u16::try_from(h),
                    i16::try_from(x),
                    i16::try_from(y),
                ) else {
                    return Raster::TooLarge;
                };
                out.coverage.extend_from_slice(self.image.pixels());
                Raster::Coverage {
                    size: [w, h],
                    bearing: [x, y],
                }
            }
        }
    }
}

/// The device's running raster worker: dropped, it asks the worker to
/// return once its chunk is done, and its thread ends on its own (it is
/// not waited for).
pub(crate) struct GlyphWorker(RasterStop);

impl GlyphWorker {
    /// Start `shared`'s raster worker over `fonts` on a `kui-raster`
    /// thread. `None` when the device has a worker already or the thread
    /// could not start (windows then show no glyph that is not resident).
    pub(crate) fn start(shared: &Arc<DeviceShared>, fonts: &FontLibrary) -> Option<Self> {
        let worker = shared.raster_worker()?;
        let stop = worker.stopper();
        let source = TextSource::new(fonts);
        let thread = std::thread::Builder::new()
            .name("kui-raster".into())
            .spawn(move || {
                if kui_frame::qos::set_current_thread_user_interactive().is_err() {
                    worker.count_qos_failure();
                }
                worker.run(source);
            });
        match thread {
            Ok(_) => Some(Self(stop)),
            Err(error) => {
                tracing::warn!(%error, "no raster worker thread: new glyphs draw nothing");
                None
            }
        }
    }
}

impl Drop for GlyphWorker {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// Queue the glyphs `phases`' engine prewarms at `scale` on `shared`'s
/// raster worker, behind every first use: on the thread that makes the
/// window, before its UI thread starts. How many were queued.
pub(crate) fn prewarm(shared: &DeviceShared, phases: &mut Phases, scale: f32) -> u32 {
    let mut keys = Vec::new();
    phases.prewarm_glyphs(scale, &mut keys);
    shared.prewarm_glyphs(
        keys.into_iter()
            .map(|key| GlyphKeyBits::from_words(key.to_bits())),
    )
}

/// Draw `drawing`'s glyph runs at `scale` device pixels per point, and
/// wake the window's UI thread with a Paint wake when rasters land after
/// their frame stopped waiting.
pub(crate) fn wire(drawing: &mut Drawing, wake: &Arc<WakeSlot>, scale: f32) {
    drawing.renderer.set_scale(scale);
    let wake = Arc::clone(wake);
    drawing
        .renderer
        .set_glyph_waker(move || wake.signal(WakeReason::PAINT));
}
