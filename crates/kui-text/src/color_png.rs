//! The PNG images of colour bitmap glyphs: their header, read at fixed
//! offsets before anything is decoded, and their decode by the `png`
//! crate into straight-alpha RGBA, bounded (F-772).
//!
//! An image is drawn only when its header and its decode agree: the
//! header's size is the size KUI places and allocates for, and a decode
//! that gives any other size, depth or channel layout fails. png reads the
//! image's rows only, so deflate data past them costs nothing. Where
//! swash's decoder drew a damaged image, png fails it: a bad CRC on
//! `IHDR`, `PLTE` or `IDAT` fails, and so does a stream that ends inside
//! its image data or right after it. Nothing after the image data is
//! read, so `IEND` and its CRC are not checked (a bad `IEND`, or any chunk
//! header in its place, draws). An ancillary chunk with a bad CRC is
//! dropped, as libpng drops it, so a damaged `tRNS` draws opaque. A
//! palette index past `PLTE` draws opaque black, as png and swash draw it.
//!
//! png 0.18.1 checks a `PLTE`'s length only against 3 to 768 bytes, and
//! panics expanding one that is not whole RGB entries; KUI refuses such a
//! palette before any row is decoded ([`readable`]).

use crate::color_glyph::MAX_SIDE;

/// The bytes every PNG starts with.
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// How many bytes [`PngHeader::read`] needs: the signature, then the
/// `IHDR` chunk's length, tag and 13 bytes of data (its CRC is the
/// decoder's to check).
pub(crate) const HEADER_LEN: usize = 29;

/// The memory png charges against its limit: the growth of its chunk
/// buffer and one line of output. Past it the decode fails. KUI asks it to
/// keep no ICC profile and no text, so a malformed one costs nothing to
/// skip. Not charged: an `eXIf` chunk, which png cannot skip and keeps a
/// copy of (up to this limit again), and its inflater tables and unfilter
/// lines (about 128 KiB). png holds about 2.3 MiB at most beyond the image
/// KUI hands it.
const DECODER_LIMIT: usize = 1 << 20;

/// What a PNG's header says, read with no decode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PngHeader {
    /// Width and height, pixels: each 1 to [`MAX_SIDE`].
    pub(crate) size: [u32; 2],
}

impl PngHeader {
    /// The header of the PNG `bytes` starts with: its signature, then an
    /// `IHDR` chunk of 13 bytes whose sides are 1 to [`MAX_SIDE`] pixels,
    /// whose bit depth its colour type allows, and whose compression,
    /// filter and interlace methods are ones the PNG spec defines. `None`
    /// for anything else, a counted failure where it is drawn.
    pub(crate) fn read(bytes: &[u8]) -> Option<Self> {
        let head: &[u8; HEADER_LEN] = bytes.get(..HEADER_LEN)?.try_into().ok()?;
        let word =
            |at: usize| u32::from_be_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]);
        if &head[..8] != SIGNATURE || word(8) != 13 || &head[12..16] != b"IHDR" {
            return None;
        }
        let size = [word(16), word(20)];
        let [depth, colour, compression, filter, interlace] =
            [head[24], head[25], head[26], head[27], head[28]];
        let allowed = match colour {
            // Grey.
            0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
            // Palette.
            3 => matches!(depth, 1 | 2 | 4 | 8),
            // RGB, grey with alpha, RGBA.
            2 | 4 | 6 => matches!(depth, 8 | 16),
            _ => false,
        };
        (size.iter().all(|side| (1..=MAX_SIDE).contains(side))
            && allowed
            && compression == 0
            && filter == 0
            && interlace <= 1)
            .then_some(Self { size })
    }
}

/// Decode the PNG `bytes` into `out` (its header's size in texels of
/// straight-alpha sRGB RGBA, 8 bits a channel, rows top to bottom) and
/// return that size. The header is read first ([`PngHeader::read`]), so
/// nothing past its bounds is allocated. Every colour type and depth the spec
/// allows comes out so (palette, transparency, grey and 16 bits expanded
/// or cut to it, interlacing undone; an APNG gives its default image).
/// `None` when the header is refused, or the image fails to decode or
/// decodes to any other size; `out` then holds nothing to draw.
pub(crate) fn decode(bytes: &[u8], out: &mut Vec<u8>) -> Option<[u32; 2]> {
    let header = PngHeader::read(bytes);
    let decoded = header.and_then(|header| decode_into(bytes, header, out));
    if decoded.is_none() {
        out.clear();
    }
    decoded.and(header).map(|header| header.size)
}

fn decode_into(bytes: &[u8], header: PngHeader, out: &mut Vec<u8>) -> Option<()> {
    let mut decoder = png::Decoder::new_with_limits(
        std::io::Cursor::new(bytes),
        png::Limits {
            bytes: DECODER_LIMIT,
        },
    );
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_ignore_text_chunk(true);
    // RGB, palette and grey gain alpha (from their tRNS when they have
    // one); 16 bits keep their high byte; under 8 bits are expanded. png
    // has no grey-to-RGB step: grey comes out as grey and alpha.
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().ok()?;
    if !readable(reader.info(), header) {
        return None;
    }
    out.clear();
    out.resize(reader.output_buffer_size()?, 0);
    let frame = reader.next_frame(out).ok()?;
    let texels = header.size[0] as usize * header.size[1] as usize;
    match layout(&frame, header)? {
        Layout::Rgba => out.truncate(texels * 4),
        Layout::GreyAlpha => {
            // In place, back to front: texel `at`'s two bytes are read
            // before any write reaches them.
            out.resize(texels * 4, 0);
            for at in (0..texels).rev() {
                let (grey, alpha) = (out[at * 2], out[at * 2 + 1]);
                out[at * 4..at * 4 + 4].copy_from_slice(&[grey, grey, grey, alpha]);
            }
        }
    }
    Some(())
}

/// Whether the PNG png read up to its image data (`info`) may have its
/// rows decoded as `header` says: it is the header's size, and a palette
/// image has a `PLTE` of whole RGB entries. png 0.18.1 checks a `PLTE`'s
/// length only against 3 to 768 bytes and panics expanding one that is not
/// a multiple of 3. `PLTE` comes before the image data and png refuses a
/// second one, so the palette checked here is the one png expands.
fn readable(info: &png::Info<'_>, header: PngHeader) -> bool {
    [info.width, info.height] == header.size
        && (info.color_type != png::ColorType::Indexed
            || info
                .palette
                .as_ref()
                .is_some_and(|palette| palette.len().is_multiple_of(3)))
}

/// How a decoded frame's bytes become RGBA texels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    /// Already RGBA, 4 bytes a texel.
    Rgba,
    /// Grey and alpha, 2 bytes a texel.
    GreyAlpha,
}

/// The layout of the frame png decoded (`frame`), when it is exactly
/// `header`'s texels: its size, 8 bits a channel, and RGBA or grey with
/// alpha filling exactly its buffer. `None` for anything else. png 0.18
/// refuses a first frame unlike its header (`BadSubFrameBounds`) before
/// this; checked again so the texels drawn are the header's whatever png
/// does.
fn layout(frame: &png::OutputInfo, header: PngHeader) -> Option<Layout> {
    if [frame.width, frame.height] != header.size || frame.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let texels = header.size[0] as usize * header.size[1] as usize;
    match frame.color_type {
        png::ColorType::Rgba if frame.buffer_size() == texels * 4 => Some(Layout::Rgba),
        png::ColorType::GrayscaleAlpha if frame.buffer_size() == texels * 2 => {
            Some(Layout::GreyAlpha)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::*;

    const HEADER: PngHeader = PngHeader { size: [3, 2] };

    /// What png read of a 3 × 2 image of `colour` with `palette`.
    fn info(colour: png::ColorType, palette: Option<&[u8]>) -> png::Info<'_> {
        let mut info = png::Info::with_size(3, 2);
        info.color_type = colour;
        info.palette = palette.map(Cow::Borrowed);
        info
    }

    /// A palette image is read only with a palette of whole RGB entries
    /// (png panics expanding any other); other colour types need none. The
    /// size must be the header's.
    #[test]
    fn a_palette_must_be_whole_rgb_entries() {
        use png::ColorType::{Indexed, Rgba};
        for len in [3, 6, 768] {
            let palette = vec![0; len];
            assert!(readable(&info(Indexed, Some(&palette)), HEADER), "{len}");
        }
        for len in [4, 5, 7, 8, 767] {
            let palette = vec![0; len];
            assert!(!readable(&info(Indexed, Some(&palette)), HEADER), "{len}");
        }
        assert!(!readable(&info(Indexed, None), HEADER), "no palette");
        assert!(readable(&info(Rgba, None), HEADER));
        assert!(readable(&info(Rgba, Some(&[0; 4])), HEADER), "not used");
        let mut wide = info(Rgba, None);
        wide.width = 4;
        assert!(!readable(&wide, HEADER), "not the header's size");
    }

    /// A frame is drawn only as the header's texels: its size (the same
    /// bytes in another shape too), 8 bits a channel, and RGBA or
    /// grey-alpha lines of exactly its width.
    #[test]
    fn a_frame_is_drawn_only_as_the_header_s_texels() {
        use png::BitDepth::{Eight, Sixteen};
        use png::ColorType::{GrayscaleAlpha, Rgb, Rgba};
        let frame = |size: [u32; 2], color_type, bit_depth, line_size| png::OutputInfo {
            width: size[0],
            height: size[1],
            color_type,
            bit_depth,
            line_size,
        };
        assert_eq!(
            layout(&frame([3, 2], Rgba, Eight, 12), HEADER),
            Some(Layout::Rgba)
        );
        assert_eq!(
            layout(&frame([3, 2], GrayscaleAlpha, Eight, 6), HEADER),
            Some(Layout::GreyAlpha)
        );
        for (name, wrong) in [
            ("wider", frame([4, 2], Rgba, Eight, 16)),
            ("taller", frame([3, 3], Rgba, Eight, 12)),
            ("shorter", frame([3, 1], Rgba, Eight, 12)),
            ("16 bits", frame([3, 2], Rgba, Sixteen, 24)),
            ("RGB", frame([3, 2], Rgb, Eight, 9)),
            ("long lines", frame([3, 2], Rgba, Eight, 13)),
            ("short lines", frame([3, 2], GrayscaleAlpha, Eight, 5)),
            // The header's bytes in another shape: only the size tells.
            ("6 by 1", frame([6, 1], Rgba, Eight, 24)),
            ("2 by 3", frame([2, 3], Rgba, Eight, 8)),
        ] {
            assert_eq!(layout(&wrong, HEADER), None, "{name}");
        }
    }
}
