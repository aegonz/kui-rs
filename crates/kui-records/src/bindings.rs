//! The window's bind groups: every binding number, and its group.
//!
//! The numbers are fixed now so that a later kind adds a binding rather
//! than moving one, and no two bindings share one, whatever their group.
//! Shaders and the renderer both read them from here. Most are in
//! [`GROUP`], which every kind's pipeline has; those of the resources a
//! kind reaches through the slot table are in [`SLOTTED_GROUP`].
//! Every storage binding is declared with `min_binding_size` equal to its
//! element's size, and each holds one element type. The same numbers, and
//! the typed declarations of the bindings whose element types exist, are
//! in [`crate::wgsl::BINDINGS_WGSL`].

/// The bind group every kind's pipeline uses.
pub const GROUP: u32 = 0;
/// The slotted resources' bind group.
///
/// It holds what a kind drawn through the slot table reads ([`GLYPHS`],
/// [`SLOTS`], [`GLYPH_HEAP`]); sprites join it ([`SPRITES`]). Only such a
/// kind's pipelines have it, and a pass sets it only when it draws one, so
/// a frame with none of them binds none of its buffers.
pub const SLOTTED_GROUP: u32 = 1;
/// The series draws' bind group, apart from [`SLOTTED_GROUP`] so glyphs
/// and the overlay band bind and track only their three buffers.
///
/// It holds [`SERIES_DRAWS`], [`SERIES_POINTS`] and [`SERIES_HEADERS`].
/// Only series pipelines have it, and a pass sets it only when it draws a
/// series run; a window with no chart never makes it.
pub const SERIES_GROUP: u32 = 2;
/// Frame globals (a uniform of at most 256 bytes).
pub const GLOBALS: u32 = 0;
/// Resolved rows ([`crate::RowResolved`]).
pub const ROWS: u32 = 1;
/// The palette ([`crate::PaletteEntry`]).
pub const PALETTE: u32 = 2;
/// The quad slab ([`crate::QuadRec`]).
pub const QUADS: u32 = 3;
/// The line slab ([`crate::LineRec`]).
pub const LINES: u32 = 4;
/// The dash table ([`crate::DashEntry`], one per dash id).
pub const DASHES: u32 = 5;
/// The glyph slab ([`crate::GlyphRec`]), in [`SLOTTED_GROUP`].
pub const GLYPHS: u32 = 6;
/// The sprite slab ([`crate::SpriteRec`]), in [`SLOTTED_GROUP`].
pub const SPRITES: u32 = 7;
/// The window's slot table ([`crate::SlotEntry`]), in [`SLOTTED_GROUP`]:
/// glyph slots `0..GLYPH_SLOTS` ([`crate::GLYPH_SLOTS`]), sprite and image
/// slots above.
pub const SLOTS: u32 = 8;
/// The series-draw slab ([`crate::SeriesDrawRec`]), in [`SERIES_GROUP`].
pub const SERIES_DRAWS: u32 = 9;
/// Reserved for series bars. Nothing declares it yet.
pub const SERIES_BARS: u32 = 10;
/// The series ranges' points (`vec2<f32>`: x and y, less the plot's base),
/// in [`SERIES_GROUP`]. A range's points lie back to back in one block.
pub const SERIES_POINTS: u32 = 11;
/// The series ranges' headers (`vec4<u32>`, one per range index), in
/// [`SERIES_GROUP`].
///
/// A header holds where the range's block starts in [`SERIES_POINTS`], its
/// first point's place in the block, its count with the block size's power
/// of two above bit 27, and the bits of its base's y (`f32`). Point `i` is
/// at `start + ((first + i) & (block - 1))`. A range that is not live
/// reads all zeros.
pub const SERIES_HEADERS: u32 = 12;
/// Effect parameters ([`crate::EffectRec::params`] indexes it).
pub const EFFECT_PARAMS: u32 = 13;
/// The clip table (rect and rounded-rect clips), indexed by the resolved
/// row's `clip`.
pub const CLIPS: u32 = 14;
/// The order ring: `u32` record indices written each frame by the drawing
/// thread, read by every kind's `vs_ordered` entry point.
pub const ORDER: u32 = 15;
/// The image slab ([`crate::ImageRec`]). Images have their own binding
/// because one storage array holds one element size.
pub const IMAGES: u32 = 16;
/// Reserved for the shadow slab (kind 7). Nothing declares it yet.
pub const SHADOWS: u32 = 17;
/// The device's glyph heap (`u32` words), in [`SLOTTED_GROUP`].
///
/// A [`crate::SlotEntry`] gives a raster's byte offset in it and its
/// format: a [`crate::SlotFormat::Coverage`] raster packs four one-byte
/// texels to a word, low byte first; a [`crate::SlotFormat::Rgba8`]
/// raster takes one word a texel.
pub const GLYPH_HEAP: u32 = 18;
/// The first texture or sampler binding (RGBA array, images, a sampler).
pub const FIRST_TEXTURE: u32 = 19;

/// The composite's bind group, apart from the window's.
///
/// The composite reads the retained target the window's group draws
/// into, so it has its own layout. Its numbers, and their typed
/// declarations, are in [`crate::wgsl::COMPOSITE_WGSL`].
pub mod composite {
    /// The composite's one bind group, bound once per layer.
    pub const GROUP: u32 = 0;
    /// The layer's texture (the retained target), a `texture_2d<f32>`
    /// read by `textureLoad`.
    pub const SOURCE: u32 = 0;
}

/// The overlay-band emitter pipeline's bind group, apart from the retained
/// kinds' main/slotted groups so retained binding counts stay unchanged.
///
/// Its numbers and typed declarations live in [`crate::wgsl::EMITTER_BINDINGS_WGSL`].
pub mod emitter {
    /// The emitter pipeline's single bind group.
    pub const GROUP: u32 = 0;
    /// Frame globals uniform ([`crate::FrameGlobals`]).
    pub const GLOBALS: u32 = 0;
    /// Resolved property rows ([`crate::RowResolved`]).
    pub const ROWS: u32 = 1;
    /// Palette entries ([`crate::PaletteEntry`]).
    pub const PALETTE: u32 = 2;
    /// Emitter record slab ([`crate::EmitterRec`]).
    pub const EMITTERS: u32 = 3;
    /// Planned-time uniform ([`crate::EmitterGlobals`]).
    pub const TIME: u32 = 4;
}

/// The vertex entry point that reads `slab[order[instance_index]]`.
pub const VS_ORDERED: &str = "vs_ordered";
/// The vertex entry point that reads `slab[instance_index]`, for big
/// contiguous runs.
pub const VS_DIRECT: &str = "vs_direct";
