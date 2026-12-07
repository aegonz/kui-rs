//! Zero-dependency RIFF/WAVE decoder for PCM16, PCM24 and IEEE-754 f32 clips,
//! mono or stereo (MT-D5 §2.9).
//!
//! Enforces strict chunk bounds, format validation, finite-sample checking and
//! the 10-second per-clip duration cap with zero panicking indexing or unwraps.

#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used)]

use crate::bank::{LoadError, MAX_CLIP_DURATION_SECS, PcmClip};

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// `KSDATAFORMAT_SUBTYPE_PCM` (`00000001-0000-0010-8000-00aa00389b71`).
const SUBTYPE_PCM: [u8; 16] = [
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// `KSDATAFORMAT_SUBTYPE_IEEE_FLOAT` (`00000003-0000-0010-8000-00aa00389b71`).
const SUBTYPE_IEEE_FLOAT: [u8; 16] = [
    0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38, 0x9B, 0x71,
];

/// Maximum accepted WAV sample rate in Hz (guards against absurd allocations).
pub const MAX_SAMPLE_RATE: u32 = 384_000;

/// Decoded floating-point PCM clip paired with its source sample rate.
#[derive(Clone, Debug)]
pub struct DecodedWav {
    /// Original WAV sample rate in Hz.
    pub sample_rate: u32,
    /// Decoded mono or stereo floating-point PCM at `sample_rate`.
    pub clip: PcmClip,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleEncoding {
    Pcm16,
    Pcm24,
    F32,
}

#[derive(Clone, Copy, Debug)]
struct WavFormat {
    encoding: SampleEncoding,
    channels: u16,
    sample_rate: u32,
    block_align: usize,
}

/// Decodes a RIFF/WAVE byte slice into normalized floating-point PCM.
///
/// Supports mono (1 channel) and stereo (2 channels) in PCM16, PCM24 and
/// IEEE-754 f32 (including `WAVE_FORMAT_EXTENSIBLE`). Enforces the 10-second
/// per-clip cap ([`MAX_CLIP_DURATION_SECS`]).
pub fn decode_wav(bytes: &[u8]) -> Result<DecodedWav, LoadError> {
    if bytes.len() < 12 {
        return Err(LoadError::InvalidWav(
            "file shorter than 12-byte RIFF header",
        ));
    }
    let riff_id = slice4(bytes, 0)?;
    if riff_id != *b"RIFF" {
        return Err(LoadError::InvalidWav("missing RIFF magic"));
    }
    let riff_size = u32::from_le_bytes(slice4(bytes, 4)?) as usize;
    if riff_size < 4 {
        return Err(LoadError::InvalidWav(
            "RIFF chunk size smaller than WAVE tag",
        ));
    }
    let riff_end = riff_size
        .checked_add(8)
        .ok_or(LoadError::InvalidWav("RIFF size overflow"))?;
    if riff_end > bytes.len() {
        return Err(LoadError::InvalidWav(
            "RIFF chunk extends past end of slice",
        ));
    }
    let wave_id = slice4(bytes, 8)?;
    if wave_id != *b"WAVE" {
        return Err(LoadError::InvalidWav("missing WAVE magic"));
    }

    let mut fmt: Option<WavFormat> = None;
    let mut data: Option<&[u8]> = None;
    let mut offset = 12usize;

    while offset < riff_end {
        let header_end = offset
            .checked_add(8)
            .ok_or(LoadError::InvalidWav("chunk offset overflow"))?;
        if header_end > riff_end {
            return Err(LoadError::InvalidWav("truncated subchunk header"));
        }
        let chunk_id = slice4(bytes, offset)?;
        let chunk_size = u32::from_le_bytes(slice4(bytes, offset + 4)?) as usize;
        let payload_end = header_end
            .checked_add(chunk_size)
            .ok_or(LoadError::InvalidWav("chunk size overflow"))?;
        if payload_end > riff_end {
            return Err(LoadError::InvalidWav("subchunk extends past RIFF payload"));
        }
        let payload = bytes
            .get(header_end..payload_end)
            .ok_or(LoadError::InvalidWav("subchunk slice out of bounds"))?;

        match &chunk_id {
            b"fmt " => {
                if fmt.is_some() {
                    return Err(LoadError::InvalidWav("duplicate fmt chunk"));
                }
                fmt = Some(parse_fmt(payload)?);
            }
            b"data" => {
                if data.is_some() {
                    return Err(LoadError::InvalidWav("duplicate data chunk"));
                }
                data = Some(payload);
            }
            _ => {}
        }

        // RIFF chunks are word-aligned (padded by 1 byte when size is odd),
        // though some encoders omit the trailing pad byte on the final chunk
        // when it ends at exact RIFF EOF (e.g. odd-frame mono PCM24).
        let padded_end = if (chunk_size & 1) != 0 && payload_end < riff_end {
            payload_end
                .checked_add(1)
                .ok_or(LoadError::InvalidWav("chunk pad overflow"))?
        } else {
            payload_end
        };
        if padded_end > riff_end {
            return Err(LoadError::InvalidWav("odd chunk padding past RIFF end"));
        }
        offset = padded_end;
    }

    let fmt = fmt.ok_or(LoadError::InvalidWav("missing fmt chunk"))?;
    let data = data.ok_or(LoadError::InvalidWav("missing data chunk"))?;
    if data.is_empty() {
        return Err(LoadError::EmptyClip);
    }
    if data.len() % fmt.block_align != 0 {
        return Err(LoadError::InvalidWav(
            "data chunk size is not a whole multiple of block_align",
        ));
    }

    let frames = data.len() / fmt.block_align;
    let max_frames = (u64::from(fmt.sample_rate)).saturating_mul(MAX_CLIP_DURATION_SECS);
    if (frames as u64) > max_frames {
        return Err(LoadError::ClipTooLong {
            frames,
            max_frames: max_frames as usize,
        });
    }

    let clip = decode_samples(data, fmt, frames)?;
    Ok(DecodedWav {
        sample_rate: fmt.sample_rate,
        clip,
    })
}

fn parse_fmt(payload: &[u8]) -> Result<WavFormat, LoadError> {
    if payload.len() < 16 {
        return Err(LoadError::InvalidWav("fmt chunk shorter than 16 bytes"));
    }
    let format_tag = u16::from_le_bytes(slice2(payload, 0)?);
    let channels = u16::from_le_bytes(slice2(payload, 2)?);
    let sample_rate = u32::from_le_bytes(slice4(payload, 4)?);
    let _byte_rate = u32::from_le_bytes(slice4(payload, 8)?);
    let block_align = u16::from_le_bytes(slice2(payload, 12)?);
    let bits_per_sample = u16::from_le_bytes(slice2(payload, 14)?);

    if channels != 1 && channels != 2 {
        return Err(LoadError::UnsupportedFormat(
            "only mono (1) and stereo (2) channels are supported",
        ));
    }
    if sample_rate == 0 || sample_rate > MAX_SAMPLE_RATE {
        return Err(LoadError::UnsupportedFormat("unsupported sample rate"));
    }

    let effective_tag = if format_tag == WAVE_FORMAT_EXTENSIBLE {
        if payload.len() < 40 {
            return Err(LoadError::InvalidWav(
                "WAVE_FORMAT_EXTENSIBLE fmt chunk shorter than 40 bytes",
            ));
        }
        let cb_size = u16::from_le_bytes(slice2(payload, 16)?);
        if cb_size < 22 {
            return Err(LoadError::InvalidWav(
                "WAVE_FORMAT_EXTENSIBLE cbSize smaller than 22",
            ));
        }
        let valid_bits = u16::from_le_bytes(slice2(payload, 18)?);
        if valid_bits != 0 && valid_bits != bits_per_sample {
            return Err(LoadError::UnsupportedFormat(
                "WAVE_FORMAT_EXTENSIBLE valid bits do not match container bit depth",
            ));
        }
        let subformat = payload
            .get(24..40)
            .ok_or(LoadError::InvalidWav("missing subformat GUID"))?;
        if subformat == SUBTYPE_PCM {
            WAVE_FORMAT_PCM
        } else if subformat == SUBTYPE_IEEE_FLOAT {
            WAVE_FORMAT_IEEE_FLOAT
        } else {
            return Err(LoadError::UnsupportedFormat(
                "unsupported WAVE_FORMAT_EXTENSIBLE subformat GUID",
            ));
        }
    } else {
        format_tag
    };

    let (encoding, bytes_per_sample) = match (effective_tag, bits_per_sample) {
        (WAVE_FORMAT_PCM, 16) => (SampleEncoding::Pcm16, 2usize),
        (WAVE_FORMAT_PCM, 24) => (SampleEncoding::Pcm24, 3usize),
        (WAVE_FORMAT_IEEE_FLOAT, 32) => (SampleEncoding::F32, 4usize),
        _ => {
            return Err(LoadError::UnsupportedFormat(
                "only PCM16, PCM24 and IEEE-754 f32 WAV encodings are supported",
            ));
        }
    };

    let expected_align = usize::from(channels) * bytes_per_sample;
    if usize::from(block_align) != expected_align {
        return Err(LoadError::InvalidWav(
            "fmt block_align does not match channels * bytes_per_sample",
        ));
    }

    Ok(WavFormat {
        encoding,
        channels,
        sample_rate,
        block_align: expected_align,
    })
}

fn decode_samples(data: &[u8], fmt: WavFormat, frames: usize) -> Result<PcmClip, LoadError> {
    let bytes_per_sample = match fmt.encoding {
        SampleEncoding::Pcm16 => 2usize,
        SampleEncoding::Pcm24 => 3usize,
        SampleEncoding::F32 => 4usize,
    };

    if fmt.channels == 1 {
        let mut left = Vec::with_capacity(frames);
        for chunk in data.chunks_exact(bytes_per_sample) {
            left.push(decode_one(chunk, fmt.encoding)?);
        }
        PcmClip::mono(left)
    } else {
        let mut left = Vec::with_capacity(frames);
        let mut right = Vec::with_capacity(frames);
        for frame in data.chunks_exact(fmt.block_align) {
            let l_bytes = frame
                .get(..bytes_per_sample)
                .ok_or(LoadError::InvalidWav("stereo left slice out of bounds"))?;
            let r_bytes = frame
                .get(bytes_per_sample..fmt.block_align)
                .ok_or(LoadError::InvalidWav("stereo right slice out of bounds"))?;
            left.push(decode_one(l_bytes, fmt.encoding)?);
            right.push(decode_one(r_bytes, fmt.encoding)?);
        }
        PcmClip::stereo(left, right)
    }
}

#[inline]
fn decode_one(sample_bytes: &[u8], encoding: SampleEncoding) -> Result<f32, LoadError> {
    match encoding {
        SampleEncoding::Pcm16 => {
            let b0 = *sample_bytes
                .first()
                .ok_or(LoadError::InvalidWav("truncated pcm16 sample"))?;
            let b1 = *sample_bytes
                .get(1)
                .ok_or(LoadError::InvalidWav("truncated pcm16 sample"))?;
            let raw = i16::from_le_bytes([b0, b1]);
            Ok(f32::from(raw) / 32_768.0)
        }
        SampleEncoding::Pcm24 => {
            let b0 = *sample_bytes
                .first()
                .ok_or(LoadError::InvalidWav("truncated pcm24 sample"))?;
            let b1 = *sample_bytes
                .get(1)
                .ok_or(LoadError::InvalidWav("truncated pcm24 sample"))?;
            let b2 = *sample_bytes
                .get(2)
                .ok_or(LoadError::InvalidWav("truncated pcm24 sample"))?;
            // Sign-extend 24-bit signed little-endian integer into i32.
            let raw = (i32::from(b2 as i8) << 16) | (i32::from(b1) << 8) | i32::from(b0);
            Ok((raw as f32) / 8_388_608.0)
        }
        SampleEncoding::F32 => {
            let bytes = slice4(sample_bytes, 0)?;
            let val = f32::from_le_bytes(bytes);
            if !val.is_finite() {
                return Err(LoadError::NonFiniteSample);
            }
            Ok(val)
        }
    }
}

#[inline]
fn slice2(bytes: &[u8], offset: usize) -> Result<[u8; 2], LoadError> {
    let b0 = *bytes
        .get(offset)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    let b1 = *bytes
        .get(offset + 1)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    Ok([b0, b1])
}

#[inline]
fn slice4(bytes: &[u8], offset: usize) -> Result<[u8; 4], LoadError> {
    let b0 = *bytes
        .get(offset)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    let b1 = *bytes
        .get(offset + 1)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    let b2 = *bytes
        .get(offset + 2)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    let b3 = *bytes
        .get(offset + 3)
        .ok_or(LoadError::InvalidWav("unexpected end of WAV slice"))?;
    Ok([b0, b1, b2, b3])
}
