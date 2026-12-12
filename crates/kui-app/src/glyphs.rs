//! Glyph rasters for a window's text: kui-text's raster faces as
//! kui-render's raster worker's source, the worker's thread, and the
//! window's wiring.
//!
//! - **The source** ([`TextSource`]): a key's words go back to kui-text's
//!   [`GlyphKey`], which the library's [`RasterFaces`] rasters on the
//!   worker's thread. Coverage, or a colour glyph's RGBA texels (straight
//!   alpha, sRGB-encoded), are copied into the worker's scratch; a colour
//!   glyph kui-text could not draw, a face the table does not hold and a
//!   raster past what a raster holds are refused as kui-render's
//!   [`Raster`] names them.
//! - **The worker** ([`GlyphWorker::start`]): one `kui-raster` thread per
//!   device, at user-interactive QoS (a frame may wait on it), started as
//!   the window opens, and stopped and joined as it closes (off the frame
//!   path, for one chunk at most). No frame rasters.
//! - **Prewarm**: the engine's prewarm keys at the window's first scale go
//!   to the worker's low queue as the window opens, before its UI thread
//!   starts ([`prewarm`]).
//! - **The window** ([`wire`]): the renderer's glyph waker, a
//!   `WakeReason::PAINT` signal to the UI thread, whose frame lands the
//!   rasters that came after their frame stopped waiting (the landing
//!   branch of `CoreWindow`'s frame). The renderer draws at the window's
//!   scale ([`Drawing::new`], `CoreWindow::resize`).

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kui_core::phase::Phases;
use kui_host::app::ui_thread::thread_cpu_time;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_records::GlyphKeyBits;
use kui_render::{DeviceShared, Raster, RasterOut, RasterSource, RasterStop};
use kui_text::{FontLibrary, GlyphKey, GlyphRasterizer, RasterError, RasterFaces, RasterImage};

use crate::drawing::Drawing;

/// kui-text's rasters for the worker: one library's faces, a rasterizer
/// and its image, all kept warm across keys. The rasterizer times its
/// large colour bitmap decodes by the worker thread's CPU time, the host's
/// clock (F-783: kui-text's engine reads none).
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
            rasterizer: GlyphRasterizer::with_decode_clock(thread_cpu_time),
            image: RasterImage::new(),
        }
    }
}

impl RasterSource for TextSource {
    fn rasterize(&mut self, key: GlyphKeyBits, out: &mut RasterOut) -> Raster {
        let Some(key) = GlyphKey::from_bits(key.words()) else {
            return Raster::UnknownFace;
        };
        let drawn = self
            .faces
            .rasterize(key, &mut self.rasterizer, &mut self.image);
        raster_of(drawn, &self.image, out)
    }
}

/// What kui-text's answer `drawn` for a key, its image `image`, hands the
/// raster worker: the pixels appended to `out`, and the raster's kind and
/// placement, or the reason it has none.
fn raster_of(drawn: Result<bool, RasterError>, image: &RasterImage, out: &mut RasterOut) -> Raster {
    match drawn {
        Err(RasterError::ColorFailed) => Raster::ColorFailed,
        Err(_) => Raster::UnknownFace,
        Ok(false) => Raster::Empty,
        Ok(true) => {
            let ([w, h], [x, y]) = (image.size(), image.offset());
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
            out.pixels.extend_from_slice(image.pixels());
            let (size, bearing) = ([w, h], [x, y]);
            if image.is_color() {
                Raster::Rgba { size, bearing }
            } else {
                Raster::Coverage { size, bearing }
            }
        }
    }
}

/// How long a dropped [`GlyphWorker`] waits for its thread to return
/// (its chunk to end) before leaving it to end on its own.
const JOIN_WAIT: Duration = Duration::from_millis(100);

/// The device's running raster worker: dropped, it asks the worker to
/// return once its chunk is done and waits for its thread, for
/// [`JOIN_WAIT`] at most (a raster that hangs is left to end on its own).
/// Then the device has no worker, and another may start, unless the
/// thread was left to end on its own.
pub(crate) struct GlyphWorker {
    stop: RasterStop,
    thread: Option<JoinHandle<()>>,
}

impl GlyphWorker {
    /// Start `shared`'s raster worker over `fonts` on a `kui-raster`
    /// thread, which builds its source first (that takes milliseconds for
    /// a full host library). `None` when the device has a worker already or
    /// the thread could not start (windows then show no glyph that is not
    /// resident).
    pub(crate) fn start(shared: &Arc<DeviceShared>, fonts: &Arc<FontLibrary>) -> Option<Self> {
        let worker = shared.raster_worker()?;
        let stop = worker.stopper();
        let fonts = Arc::clone(fonts);
        let thread = std::thread::Builder::new()
            .name("kui-raster".into())
            .spawn(move || {
                if kui_frame::qos::set_current_thread_user_interactive().is_err() {
                    worker.count_qos_failure();
                }
                let start = Instant::now();
                let source = TextSource::new(&fonts);
                drop(fonts);
                let us = start.elapsed().as_micros();
                tracing::info!(us, "raster source built");
                worker.run(source);
            });
        match thread {
            Ok(thread) => Some(Self {
                stop,
                thread: Some(thread),
            }),
            Err(error) => {
                tracing::warn!(%error, "no raster worker thread: new glyphs draw nothing");
                None
            }
        }
    }
}

impl Drop for GlyphWorker {
    fn drop(&mut self) {
        self.stop.stop();
        let Some(thread) = self.thread.take() else {
            return;
        };
        let deadline = Instant::now() + JOIN_WAIT;
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        if !thread.is_finished() {
            tracing::warn!("the raster worker did not return in time: left to end on its own");
        } else if thread.join().is_err() {
            tracing::warn!("the raster worker's thread panicked");
        }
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

/// Wake the window's UI thread with `WakeReason::PAINT` when rasters land
/// after their frame stopped waiting.
pub(crate) fn wire(drawing: &mut Drawing, wake: &Arc<WakeSlot>) {
    let wake = Arc::clone(wake);
    drawing
        .renderer
        .set_glyph_waker(move || wake.signal(WakeReason::PAINT));
}

#[cfg(all(test, feature = "testing"))]
mod tests {
    use kui_render::{Raster, RasterOut, RasterSource};
    use kui_text::testing::{PLEX_SANS_FAMILY, plex_sans};
    use kui_text::{FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, TextEngine, TextStyle};

    use super::{TextSource, raster_of};
    use kui_records::GlyphKeyBits;

    /// The keys of `text` in `fonts`, at 24 points and scale 2.
    fn keys(fonts: &FontLibrary, text: &str) -> Vec<GlyphKey> {
        let mut engine = TextEngine::new(fonts);
        let style = TextStyle::default()
            .font_family(PLEX_SANS_FAMILY)
            .font_size(24.0);
        let shaped = engine.shape_style(text, &style, None, 2.0);
        (shaped.glyph_runs().iter())
            .flat_map(|run| run.located())
            .map(|(key, _)| key)
            .collect()
    }

    fn bits(key: GlyphKey) -> GlyphKeyBits {
        GlyphKeyBits::from_words(key.to_bits())
    }

    /// The worker's rasterizer times its large colour bitmap decodes by the
    /// thread's CPU time (F-783), so a colour face whose decodes are slow
    /// is spent; kui-text's own rasterizer times none.
    #[test]
    fn the_worker_s_rasterizer_times_its_colour_decodes() {
        let fonts = plex_sans();
        assert!(TextSource::new(&fonts).rasterizer.times_decodes());
        assert!(!GlyphRasterizer::new().times_decodes(), "anchor");
    }

    /// A letter's coverage is kui-text's raster, its size and bearing
    /// (top-left, y down) kui-text's; a space is empty; words no key has,
    /// and a key of another library, are refused as an unknown face.
    #[test]
    fn the_source_rasters_a_letter_as_kui_text_does_and_refuses_what_it_cannot() {
        let fonts = plex_sans();
        let [letter, space] = keys(&fonts, "g ")[..] else {
            panic!("two glyphs");
        };
        let mut source = TextSource::new(&fonts);
        let mut out = RasterOut::default();
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        assert_eq!(
            fonts
                .raster_faces()
                .rasterize(letter, &mut rasterizer, &mut image),
            Ok(true)
        );
        let ([w, h], [x, y]) = (image.size(), image.offset());
        assert_eq!(
            source.rasterize(bits(letter), &mut out),
            Raster::Coverage {
                size: [w as u16, h as u16],
                bearing: [x as i16, y as i16],
            }
        );
        assert!(y < 0 && h > 0, "a descender's top is above the baseline");
        assert_eq!(out.pixels, image.pixels());
        out.pixels.clear();
        assert_eq!(source.rasterize(bits(space), &mut out), Raster::Empty);
        assert!(out.pixels.is_empty());
        assert_eq!(
            source.rasterize(GlyphKeyBits::from_words([0; 4]), &mut out),
            Raster::UnknownFace
        );
        let other = keys(&plex_sans(), "g")[0];
        assert_eq!(source.rasterize(bits(other), &mut out), Raster::UnknownFace);
    }

    /// Each of kui-text's failures is its own counted reason: a colour
    /// glyph kui-text cannot draw is `ColorFailed`, a face it cannot reach
    /// is an unknown face; neither hands on pixels.
    #[test]
    fn kui_text_failures_map_to_their_reasons() {
        let image = RasterImage::new();
        let mut out = RasterOut::default();
        for (drawn, raster) in [
            (Err(kui_text::RasterError::ColorFailed), Raster::ColorFailed),
            (Err(kui_text::RasterError::FaceFailed), Raster::UnknownFace),
            (Err(kui_text::RasterError::UnknownFace), Raster::UnknownFace),
            (
                Err(kui_text::RasterError::OtherLibrary),
                Raster::UnknownFace,
            ),
            (Ok(false), Raster::Empty),
        ] {
            assert_eq!(raster_of(drawn, &image, &mut out), raster, "{drawn:?}");
            assert!(out.pixels.is_empty());
        }
    }

    /// A colour glyph (Apple Color Emoji, by fallback) comes out RGBA:
    /// kui-text's straight-alpha sRGB texels, four bytes each, at its size
    /// and bearing.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_source_rasters_an_emoji_as_rgba() {
        let fonts = kui_text::FontLibrary::builder()
            .system_fonts(kui_text::SystemFonts::Curated)
            .app_family("Apple Color Emoji")
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY)
            .build();
        let [grin] = keys(&fonts, "\u{1F600}")[..] else {
            panic!("one glyph");
        };
        let mut source = TextSource::new(&fonts);
        let mut out = RasterOut::default();
        let (mut rasterizer, mut image) = (GlyphRasterizer::new(), RasterImage::new());
        assert_eq!(
            fonts
                .raster_faces()
                .rasterize(grin, &mut rasterizer, &mut image),
            Ok(true)
        );
        assert!(image.is_color());
        let ([w, h], [x, y]) = (image.size(), image.offset());
        assert_eq!(
            source.rasterize(bits(grin), &mut out),
            Raster::Rgba {
                size: [w as u16, h as u16],
                bearing: [x as i16, y as i16],
            }
        );
        assert_eq!((w, h), (48, 48), "1 em at 24 points and scale 2");
        assert_eq!(out.pixels.len(), 48 * 48 * 4);
        assert_eq!(out.pixels, image.pixels());
    }
}
