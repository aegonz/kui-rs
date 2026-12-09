//! The PNG images of colour bitmap glyphs: their header, read at fixed
//! offsets before anything is decoded, and their decode by the `png`
//! crate into straight-alpha RGBA, bounded (F-772).
//!
//! An image is drawn only when its header and its decode agree: the
//! header's size is the size KUI places and allocates for, and a decode
//! that gives any other size, depth or channel layout fails. png reads the
//! image's rows only, so deflate data past them costs nothing. Where
//! swash's decoder drew a damaged image, png fails it: a bad CRC on a
//! critical chunk (`IHDR`, `PLTE`, `IDAT`, `IEND`), or no `IEND`. An
//! ancillary chunk with a bad CRC is dropped, as libpng drops it, so a
//! damaged `tRNS` draws opaque.

use crate::color_glyph::MAX_SIDE;

/// The bytes every PNG starts with.
const SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

/// How many bytes [`PngHeader::read`] needs: the signature, then the
/// `IHDR` chunk's length, tag and 13 bytes of data (its CRC is the
/// decoder's to check).
pub(crate) const HEADER_LEN: usize = 29;

/// The memory png may take for itself beyond the image KUI hands it: a
/// line of output and the chunks it keeps. KUI asks it to keep no ICC
/// profile and no text, so a malformed one costs nothing to skip.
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

/// Decode the PNG `bytes` into `out`: its header's size in texels of
/// straight-alpha sRGB RGBA, 8 bits a channel, rows top to bottom, and
/// that size. The header is read first ([`PngHeader::read`]), so nothing
/// past its bounds is allocated. Every colour type and depth the spec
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
    let info = reader.info();
    if [info.width, info.height] != header.size {
        return None;
    }
    out.clear();
    out.resize(reader.output_buffer_size()?, 0);
    let frame = reader.next_frame(out).ok()?;
    // png 0.18 refuses a first frame unlike its header (`BadSubFrameBounds`)
    // before this; checked again so the texels below are the header's
    // whatever png does.
    if [frame.width, frame.height] != header.size || frame.bit_depth != png::BitDepth::Eight {
        return None;
    }
    let texels = header.size[0] as usize * header.size[1] as usize;
    match frame.color_type {
        png::ColorType::Rgba if frame.buffer_size() == texels * 4 => out.truncate(texels * 4),
        png::ColorType::GrayscaleAlpha if frame.buffer_size() == texels * 2 => {
            // In place, back to front: texel `at`'s two bytes are read
            // before any write reaches them.
            out.resize(texels * 4, 0);
            for at in (0..texels).rev() {
                let (grey, alpha) = (out[at * 2], out[at * 2 + 1]);
                out[at * 4..at * 4 + 4].copy_from_slice(&[grey, grey, grey, alpha]);
            }
        }
        _ => return None,
    }
    Some(())
}
