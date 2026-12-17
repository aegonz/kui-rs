//! AU-1b bank loading, WAV decoding, offline windowed-sinc resampling,
//! generation-reclaimed IO bank tables and rate-change worker tests
//! (MT-D5 §2.9, §5 AU-1b tests 1, 3 and 4).

use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use kui_frame::counted::until;

use kui_audio::testing::{FakeOutput, FakeOutputConfig};
use kui_audio::{
    AudioConfig, Clip, LoadError, MAX_BANK_BYTES, MAX_CLIP_DURATION_SECS, PcmClip, RunState, Scope,
    Sent, Sound, SoundBank, decode_wav, resample_channel, resample_clip,
};

/// How long a wait for something that must come may run, in counted time
/// (kui-frame's `counted`): a stop of the test run, as a timing check's
/// freeze stops it whole, counts at most one poll gap.
const MUST_COME: Duration = Duration::from_mins(1);

/// Waits up to [`MUST_COME`] of counted time for a fake's `wait_until_*`
/// check to hold, asking it with a zero timeout (one look) each poll.
fn reaches(look: impl Fn(Duration) -> bool) -> bool {
    until(MUST_COME, || look(Duration::ZERO))
}

// ---------------------------------------------------------------------------
// Synthetic WAV builders (zero external fixtures)
// ---------------------------------------------------------------------------

fn build_wav(format_tag: u16, channels: u16, sample_rate: u32, bits: u16, data: &[u8]) -> Vec<u8> {
    let block_align = channels * (bits / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut fmt = Vec::with_capacity(16);
    fmt.extend_from_slice(&format_tag.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&sample_rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    wrap_riff(&[(*b"fmt ", &fmt), (*b"data", data)])
}

fn build_wav_extensible(
    channels: u16,
    sample_rate: u32,
    bits: u16,
    is_float: bool,
    data: &[u8],
) -> Vec<u8> {
    let block_align = channels * (bits / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let mut fmt = Vec::with_capacity(40);
    fmt.extend_from_slice(&0xFFFE_u16.to_le_bytes());
    fmt.extend_from_slice(&channels.to_le_bytes());
    fmt.extend_from_slice(&sample_rate.to_le_bytes());
    fmt.extend_from_slice(&byte_rate.to_le_bytes());
    fmt.extend_from_slice(&block_align.to_le_bytes());
    fmt.extend_from_slice(&bits.to_le_bytes());
    fmt.extend_from_slice(&22_u16.to_le_bytes()); // cbSize
    fmt.extend_from_slice(&bits.to_le_bytes()); // wValidBitsPerSample
    fmt.extend_from_slice(&0_u32.to_le_bytes()); // dwChannelMask
    let subformat: [u8; 16] = if is_float {
        [
            0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
            0x9B, 0x71,
        ]
    } else {
        [
            0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xAA, 0x00, 0x38,
            0x9B, 0x71,
        ]
    };
    fmt.extend_from_slice(&subformat);
    wrap_riff(&[(*b"fmt ", &fmt), (*b"data", data)])
}

fn wrap_riff(chunks: &[([u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(b"WAVE");
    for &(id, payload) in chunks {
        body.extend_from_slice(&id);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            body.push(0);
        }
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn encode_pcm16(samples: &[i16]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

fn encode_pcm24(samples: &[i32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 3);
    for &s in samples {
        let le = s.to_le_bytes();
        bytes.extend_from_slice(&le[..3]);
    }
    bytes
}

fn encode_f32(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &s in samples {
        bytes.extend_from_slice(&s.to_le_bytes());
    }
    bytes
}

/// Const 44.1 kHz PCM16 mono WAV builder for static `SoundBank` integration tests.
const fn const_pcm16_mono_wav<const N: usize, const TOTAL: usize>(
    sample_rate: u32,
    samples: [i16; N],
) -> [u8; TOTAL] {
    assert!(TOTAL == 44 + N * 2);
    let mut out = [0u8; TOTAL];
    let data_bytes = (N * 2) as u32;
    let riff_size = 36 + data_bytes;
    let byte_rate = sample_rate * 2;

    out[0] = b'R';
    out[1] = b'I';
    out[2] = b'F';
    out[3] = b'F';
    let rs = riff_size.to_le_bytes();
    out[4] = rs[0];
    out[5] = rs[1];
    out[6] = rs[2];
    out[7] = rs[3];
    out[8] = b'W';
    out[9] = b'A';
    out[10] = b'V';
    out[11] = b'E';

    out[12] = b'f';
    out[13] = b'm';
    out[14] = b't';
    out[15] = b' ';
    out[16] = 16;
    out[20] = 1; // PCM
    out[22] = 1; // mono
    let sr = sample_rate.to_le_bytes();
    out[24] = sr[0];
    out[25] = sr[1];
    out[26] = sr[2];
    out[27] = sr[3];
    let br = byte_rate.to_le_bytes();
    out[28] = br[0];
    out[29] = br[1];
    out[30] = br[2];
    out[31] = br[3];
    out[32] = 2; // block_align
    out[34] = 16; // bits_per_sample

    out[36] = b'd';
    out[37] = b'a';
    out[38] = b't';
    out[39] = b'a';
    let ds = data_bytes.to_le_bytes();
    out[40] = ds[0];
    out[41] = ds[1];
    out[42] = ds[2];
    out[43] = ds[3];

    let mut i = 0;
    while i < N {
        let b = samples[i].to_le_bytes();
        out[44 + i * 2] = b[0];
        out[44 + i * 2 + 1] = b[1];
        i += 1;
    }
    out
}

const fn const_dc_samples<const N: usize>(val: i16) -> [i16; N] {
    [val; N]
}

static WAV_CLIP_ALERT: [u8; 44 + 512 * 2] =
    const_pcm16_mono_wav::<512, { 44 + 512 * 2 }>(44_100, const_dc_samples::<512>(8_192));
static WAV_CLIP_LOOP: [u8; 44 + 1_024 * 2] =
    const_pcm16_mono_wav::<1_024, { 44 + 1_024 * 2 }>(44_100, const_dc_samples::<1_024>(16_384));

static WAV_BANK: SoundBank = SoundBank {
    name: "wav-bank",
    clips: &[
        Clip {
            name: "alert",
            wav: &WAV_CLIP_ALERT,
        },
        Clip {
            name: "loop",
            wav: &WAV_CLIP_LOOP,
        },
    ],
};

const WAV_ALERT: Sound = Sound::new(&WAV_BANK, 0);
const WAV_LOOP: Sound = Sound::new(&WAV_BANK, 1);

// ---------------------------------------------------------------------------
// AU-1b Test 1a: Exact PCM16, PCM24, f32 & EXTENSIBLE mono/stereo decoding
// ---------------------------------------------------------------------------

#[test]
fn wav_pcm16_pcm24_f32_and_extensible_mono_stereo_decode_exact() {
    // PCM16 mono
    let pcm16_vals: [i16; 5] = [i16::MIN, -16_384, 0, 16_384, i16::MAX];
    let wav16_m = build_wav(1, 1, 44_100, 16, &encode_pcm16(&pcm16_vals));
    let dec = decode_wav(&wav16_m).expect("pcm16 mono");
    assert_eq!(dec.sample_rate, 44_100);
    assert!(dec.clip.is_mono());
    let (l, r) = dec.clip.channels();
    assert_eq!(l, r);
    for (&got, &raw) in l.iter().zip(&pcm16_vals) {
        assert_eq!(got.to_bits(), (f32::from(raw) / 32_768.0).to_bits());
    }

    // PCM16 stereo
    let pcm16_st: [i16; 6] = [-32_768, 16_384, 0, -8_192, 32_767, -1];
    let wav16_s = build_wav(1, 2, 48_000, 16, &encode_pcm16(&pcm16_st));
    let dec = decode_wav(&wav16_s).expect("pcm16 stereo");
    assert_eq!(dec.sample_rate, 48_000);
    assert!(!dec.clip.is_mono());
    let (l, r) = dec.clip.channels();
    assert_eq!(l.len(), 3);
    assert_eq!(l[0], -1.0);
    assert_eq!(r[0], 0.5);
    assert_eq!(l[1], 0.0);
    assert_eq!(r[1], -0.25);
    assert_eq!(l[2].to_bits(), (32_767.0_f32 / 32_768.0).to_bits());
    assert_eq!(r[2].to_bits(), (-1.0_f32 / 32_768.0).to_bits());

    // PCM24 mono (exact sign extension across negative & positive extremes)
    let pcm24_vals: [i32; 5] = [-8_388_608, -4_194_304, -1, 0, 8_388_607];
    let wav24_m = build_wav(1, 1, 96_000, 24, &encode_pcm24(&pcm24_vals));
    let dec = decode_wav(&wav24_m).expect("pcm24 mono");
    assert_eq!(dec.sample_rate, 96_000);
    let (l, _) = dec.clip.channels();
    for (&got, &raw) in l.iter().zip(&pcm24_vals) {
        assert_eq!(
            got.to_bits(),
            ((raw as f32) / 8_388_608.0).to_bits(),
            "pcm24 mismatch for raw={raw}: got={got}"
        );
    }

    // Odd-sized final PCM24 mono `data` chunk (3 frames = 9 bytes) with NO
    // trailing RIFF pad byte at exact EOF (produced by some encoders).
    let pcm24_odd: [i32; 3] = [-8_388_608, 0, 4_194_304];
    let odd_data = encode_pcm24(&pcm24_odd);
    assert_eq!(odd_data.len(), 9);
    let mut odd_wav = Vec::new();
    odd_wav.extend_from_slice(b"RIFF");
    let riff_size = (4 + (8 + 16) + (8 + odd_data.len())) as u32;
    odd_wav.extend_from_slice(&riff_size.to_le_bytes());
    odd_wav.extend_from_slice(b"WAVE");
    odd_wav.extend_from_slice(b"fmt ");
    odd_wav.extend_from_slice(&16_u32.to_le_bytes());
    odd_wav.extend_from_slice(&1_u16.to_le_bytes());
    odd_wav.extend_from_slice(&1_u16.to_le_bytes());
    odd_wav.extend_from_slice(&48_000_u32.to_le_bytes());
    odd_wav.extend_from_slice(&(48_000_u32 * 3).to_le_bytes());
    odd_wav.extend_from_slice(&3_u16.to_le_bytes());
    odd_wav.extend_from_slice(&24_u16.to_le_bytes());
    odd_wav.extend_from_slice(b"data");
    odd_wav.extend_from_slice(&(odd_data.len() as u32).to_le_bytes());
    odd_wav.extend_from_slice(&odd_data);
    let dec = decode_wav(&odd_wav).expect("odd-sized final pcm24 chunk at EOF");
    assert_eq!(dec.clip.channels().0, &[-1.0, 0.0, 0.5]);

    // PCM24 stereo
    let pcm24_st: [i32; 4] = [-8_388_608, 4_194_304, -2_097_152, 8_388_607];
    let wav24_s = build_wav(1, 2, 48_000, 24, &encode_pcm24(&pcm24_st));
    let dec = decode_wav(&wav24_s).expect("pcm24 stereo");
    let (l, r) = dec.clip.channels();
    assert_eq!(l, &[-1.0, -0.25]);
    assert_eq!(r[0], 0.5);
    assert_eq!(r[1].to_bits(), (8_388_607.0_f32 / 8_388_608.0).to_bits());

    // IEEE-754 f32 mono & stereo
    let f32_vals: [f32; 4] = [-1.0, -0.125, 0.0, 0.75];
    let wavf_m = build_wav(3, 1, 48_000, 32, &encode_f32(&f32_vals));
    let dec = decode_wav(&wavf_m).expect("f32 mono");
    assert_eq!(dec.clip.channels().0, &f32_vals);

    let wavf_s = build_wav(3, 2, 44_100, 32, &encode_f32(&f32_vals));
    let dec = decode_wav(&wavf_s).expect("f32 stereo");
    assert_eq!(dec.clip.channels().0, &[-1.0, 0.0]);
    assert_eq!(dec.clip.channels().1, &[-0.125, 0.75]);

    // WAVE_FORMAT_EXTENSIBLE (PCM24 + f32) + odd-sized JUNK ancillary chunk
    let wav_ext_24 = build_wav_extensible(1, 48_000, 24, false, &encode_pcm24(&pcm24_vals));
    let dec = decode_wav(&wav_ext_24).expect("extensible pcm24");
    assert_eq!(dec.clip.channels().0[0], -1.0);
    assert_eq!(dec.clip.channels().0[2], -1.0 / 8_388_608.0);

    let wav_ext_f32 = build_wav_extensible(2, 48_000, 32, true, &encode_f32(&f32_vals));
    let dec = decode_wav(&wav_ext_f32).expect("extensible f32");
    assert_eq!(dec.clip.channels().0, &[-1.0, 0.0]);
    assert_eq!(dec.clip.channels().1, &[-0.125, 0.75]);

    // Ancillary JUNK chunk with odd length (3 bytes -> 1 pad byte per RIFF spec)
    let mut fmt = Vec::new();
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&1_u16.to_le_bytes());
    fmt.extend_from_slice(&48_000_u32.to_le_bytes());
    fmt.extend_from_slice(&96_000_u32.to_le_bytes());
    fmt.extend_from_slice(&2_u16.to_le_bytes());
    fmt.extend_from_slice(&16_u16.to_le_bytes());
    let data = encode_pcm16(&[16_384, -16_384]);
    let wav_junk = wrap_riff(&[
        (*b"JUNK", b"abc"),
        (*b"fmt ", &fmt),
        (*b"LIST", b"12345"),
        (*b"data", &data),
    ]);
    let dec = decode_wav(&wav_junk).expect("odd-padded ancillary chunks");
    assert_eq!(dec.clip.channels().0, &[0.5, -0.5]);
}

// ---------------------------------------------------------------------------
// AU-1b Test 1b: Caps and malformed WAV rejection
// ---------------------------------------------------------------------------

#[test]
fn wav_rejects_malformed_unsupported_nonfinite_and_caps() {
    assert!(matches!(decode_wav(b""), Err(LoadError::InvalidWav(_))));
    assert!(matches!(
        decode_wav(b"NOT_RIFF_1234"),
        Err(LoadError::InvalidWav(_))
    ));
    assert!(matches!(
        decode_wav(b"RIFF\x04\x00\x00\x00NOPE"),
        Err(LoadError::InvalidWav(_))
    ));
    // Truncated RIFF size
    assert!(matches!(
        decode_wav(b"RIFF\xff\x00\x00\x00WAVE"),
        Err(LoadError::InvalidWav(_))
    ));
    // Empty data chunk
    let empty_data = build_wav(1, 1, 48_000, 16, &[]);
    assert_eq!(decode_wav(&empty_data).unwrap_err(), LoadError::EmptyClip);
    // Partial trailing frame
    let partial = build_wav(1, 1, 48_000, 16, &[0, 1, 2]);
    assert!(matches!(
        decode_wav(&partial),
        Err(LoadError::InvalidWav(_))
    ));
    // Unsupported format tag (e.g. ALAW = 6)
    let alaw = build_wav(6, 1, 48_000, 16, &[0, 0]);
    assert!(matches!(
        decode_wav(&alaw),
        Err(LoadError::UnsupportedFormat(_))
    ));
    // Unsupported channels (3)
    let ch3 = build_wav(1, 3, 48_000, 16, &[0; 6]);
    assert!(matches!(
        decode_wav(&ch3),
        Err(LoadError::UnsupportedFormat(_))
    ));
    // Unsupported bit depth (8-bit PCM)
    let pcm8 = build_wav(1, 1, 48_000, 8, &[128, 128]);
    assert!(matches!(
        decode_wav(&pcm8),
        Err(LoadError::UnsupportedFormat(_))
    ));
    // Zero sample rate
    let sr0 = build_wav(1, 1, 0, 16, &[0, 0]);
    assert!(matches!(
        decode_wav(&sr0),
        Err(LoadError::UnsupportedFormat(_))
    ));
    // Non-finite f32 sample (NaN and +Inf)
    let nan_wav = build_wav(3, 1, 48_000, 32, &encode_f32(&[0.0, f32::NAN]));
    assert_eq!(
        decode_wav(&nan_wav).unwrap_err(),
        LoadError::NonFiniteSample
    );
    let inf_wav = build_wav(3, 1, 48_000, 32, &encode_f32(&[f32::INFINITY]));
    assert_eq!(
        decode_wav(&inf_wav).unwrap_err(),
        LoadError::NonFiniteSample
    );

    // 10-second per-clip duration cap (at 8 kHz: 80_000 frames OK, 80_001 fails).
    let max_ok_frames = (8_000 * MAX_CLIP_DURATION_SECS) as usize;
    let ok_10s = build_wav(1, 1, 8_000, 16, &vec![0u8; max_ok_frames * 2]);
    assert_eq!(
        decode_wav(&ok_10s).expect("10s exact").clip.len(),
        max_ok_frames
    );
    let over_10s = build_wav(1, 1, 8_000, 16, &vec![0u8; (max_ok_frames + 1) * 2]);
    assert!(matches!(
        decode_wav(&over_10s),
        Err(LoadError::ClipTooLong { .. })
    ));

    // 16 MiB per-bank cap (via load_pcm with 5 stereo 10s clips @ 48 kHz > 16 MiB).
    let (audio, _fake) =
        FakeOutput::open_manual(AudioConfig::default(), FakeOutputConfig::default()).expect("open");
    static BIG_BANK: SoundBank = SoundBank {
        name: "big-bank",
        clips: &[
            Clip {
                name: "c0",
                wav: &[],
            },
            Clip {
                name: "c1",
                wav: &[],
            },
            Clip {
                name: "c2",
                wav: &[],
            },
            Clip {
                name: "c3",
                wav: &[],
            },
            Clip {
                name: "c4",
                wav: &[],
            },
        ],
    };
    let big_clip = PcmClip::stereo(vec![0.1; 480_000], vec![0.1; 480_000]).expect("10s stereo");
    assert!(big_clip.byte_len() * 5 > MAX_BANK_BYTES);
    let err = audio.load_pcm(&BIG_BANK, vec![big_clip; 5]).unwrap_err();
    assert!(
        matches!(err, LoadError::BankTooLarge { bytes, max_bytes } if bytes > MAX_BANK_BYTES && max_bytes == MAX_BANK_BYTES),
        "expected BankTooLarge, got {err:?}"
    );

    // 16-bank cap: 16 distinct static banks succeed, 17th refuses with TooManyBanks.
    assert_sixteen_bank_cap(&audio);
}

fn assert_sixteen_bank_cap(audio: &kui_audio::Audio) {
    macro_rules! def_bank {
        ($name:ident) => {
            static $name: SoundBank = SoundBank {
                name: stringify!($name),
                clips: &[Clip {
                    name: "c",
                    wav: &WAV_CLIP_ALERT,
                }],
            };
        };
    }
    def_bank!(B00);
    def_bank!(B01);
    def_bank!(B02);
    def_bank!(B03);
    def_bank!(B04);
    def_bank!(B05);
    def_bank!(B06);
    def_bank!(B07);
    def_bank!(B08);
    def_bank!(B09);
    def_bank!(B10);
    def_bank!(B11);
    def_bank!(B12);
    def_bank!(B13);
    def_bank!(B14);
    def_bank!(B15);
    def_bank!(B16);
    let banks_16: [&'static SoundBank; 16] = [
        &B00, &B01, &B02, &B03, &B04, &B05, &B06, &B07, &B08, &B09, &B10, &B11, &B12, &B13, &B14,
        &B15,
    ];
    for b in banks_16 {
        audio.load(b).expect("within 16-bank cap");
    }
    assert_eq!(audio.load(&B16).unwrap_err(), LoadError::TooManyBanks);
}

// ---------------------------------------------------------------------------
// AU-1b Test 1c: Resampler accuracy within -90 dB of analytical reference
// ---------------------------------------------------------------------------

fn sine_error_db(src_rate: u32, dst_rate: u32, freqs_hz: &[f64]) -> f64 {
    let duration_s = 0.12_f64;
    let src_len = (f64::from(src_rate) * duration_s).round() as usize;
    let amp = 0.8 / (freqs_hz.len() as f64);
    let mut src = Vec::with_capacity(src_len);
    for i in 0..src_len {
        let t = (i as f64) / f64::from(src_rate);
        let mut s = 0.0_f64;
        for &f in freqs_hz {
            s += amp * (2.0 * PI * f * t).sin();
        }
        src.push(s as f32);
    }

    let out_len =
        ((src_len as u128) * u128::from(dst_rate)).div_ceil(u128::from(src_rate)) as usize;
    let got = resample_channel(&src, out_len, src_rate, dst_rate);
    assert_eq!(got.len(), out_len);

    // Exclude the filter's half-support transient margin at both ends.
    let margin = 128usize;
    assert!(out_len > margin * 2 + 256);

    let mut err_sq = 0.0_f64;
    let mut ref_sq = 0.0_f64;
    for (i, &sample) in got.iter().enumerate().take(out_len - margin).skip(margin) {
        let t = (i as f64) / f64::from(dst_rate);
        let mut expected = 0.0_f64;
        for &f in freqs_hz {
            expected += amp * (2.0 * PI * f * t).sin();
        }
        let diff = f64::from(sample) - expected;
        err_sq += diff * diff;
        ref_sq += expected * expected;
    }
    10.0 * (err_sq / ref_sq).max(1e-30).log10()
}

#[test]
fn resampler_44100_to_48000_and_other_ratios_within_minus_90db() {
    // Primary MT-D5 §5 AU-1b test 1 target: 44.1 -> 48 kHz within -90 dB.
    for freqs in [
        &[1_000.0][..],
        &[5_000.0][..],
        &[12_000.0][..],
        &[997.0, 4_001.0, 11_003.0][..],
    ] {
        let db = sine_error_db(44_100, 48_000, freqs);
        assert!(
            db < -90.0,
            "44.1 -> 48 kHz error {db:.2} dB >= -90 dB for freqs={freqs:?}"
        );
    }

    // Downsampling & other standard + non-polyphase ratios.
    for (src_rate, dst_rate) in [
        (48_000, 44_100),
        (44_100, 96_000),
        (96_000, 48_000),
        (44_100, 47_999), // exercises direct fallback (> 512 phases)
    ] {
        let db = sine_error_db(src_rate, dst_rate, &[1_000.0, 6_000.0]);
        assert!(
            db < -90.0,
            "{src_rate} -> {dst_rate} Hz error {db:.2} dB >= -90 dB"
        );
    }

    // Same-rate pass-through is bit-exact.
    let stereo = PcmClip::stereo(vec![0.125, -0.25, 0.5], vec![-0.5, 0.25, -0.125]).expect("clip");
    let same = resample_clip(&stereo, 48_000, 48_000).expect("same rate");
    assert_eq!(same.channels().0, stereo.channels().0);
    assert_eq!(same.channels().1, stereo.channels().1);

    // Stereo clip resamples both channels independently.
    let resampled_st = resample_clip(&stereo, 44_100, 48_000).expect("stereo resample");
    assert!(!resampled_st.is_mono());
    assert!(resampled_st.len() >= 3);
}

// ---------------------------------------------------------------------------
// AU-1b Test 3: Unload between push and drain; live voice & parked loop hold
// old generation until ended
// ---------------------------------------------------------------------------

#[test]
fn unload_between_push_and_drain_and_live_voice_generation_hold() {
    let cfg = AudioConfig {
        ring: 64,
        frames: 128,
        ..Default::default()
    };
    let (audio, mut fake) =
        FakeOutput::open_manual(cfg, FakeOutputConfig::default()).expect("manual open");
    audio.load(&WAV_BANK).expect("load wav bank");
    let tx = audio.tx();
    assert!(fake.manual_start());

    // 1. Unload between push and drain plays silence and counts `unknown_at_io`.
    assert_eq!(tx.play(WAV_ALERT), Sent::Queued);
    audio.unload(&WAV_BANK);
    let (l, r, res) = fake.drive_callback(1_000_000, 1_000_000, true);
    assert!(res.is_silence, "unloaded bank must not play");
    assert!(l.iter().all(|&s| s == 0.0) && r.iter().all(|&s| s == 0.0));
    assert_eq!(audio.stats().unknown_at_io, 1);

    // Next callback saw the new generation with 0 voices -> retired table freed!
    fake.reclaim_retired_banks();
    assert_eq!(fake.retired_table_count(), 0);

    // 2. Live voice holds its old generation across unload until it finishes.
    audio.load(&WAV_BANK).expect("reload wav bank");
    assert_eq!(tx.play(WAV_ALERT), Sent::Queued);
    let (l1, _, res1) = fake.drive_callback(4_000_000, 4_000_000, true);
    assert!(!res1.is_silence);
    assert_eq!(res1.active_voices, 1);
    assert!(l1[0] > 0.1, "first buffer must mix decoded WAV");

    // Unload while voice is still playing (~558 resampled frames -> ~4 more buffers).
    audio.unload(&WAV_BANK);
    assert_eq!(
        fake.retired_table_count(),
        1,
        "old table must stay retired while live voice reads it"
    );

    // Continue playing through to completion; table stays alive while voice runs.
    let mut ts = 7_000_000_u64;
    let mut still_playing_buffers = 0usize;
    loop {
        fake.reclaim_retired_banks();
        let (lb, _, rb) = fake.drive_callback(ts, ts, true);
        ts += 3_000_000;
        if rb.active_voices > 0 {
            still_playing_buffers += 1;
            assert!(
                lb.iter().any(|&s| s > 0.1),
                "voice must keep reading valid PCM from retired table"
            );
            assert!(
                fake.retired_table_count() >= 1,
                "retired table must NOT be freed while voice is still active"
            );
        } else {
            break;
        }
    }
    assert!(still_playing_buffers >= 2);
    // Voice ended and IO acknowledged the newer table -> reclaim frees it!
    fake.reclaim_retired_banks();
    assert_eq!(
        fake.retired_table_count(),
        0,
        "old generation must be freed once live voice finishes"
    );

    // 3. A parked app loop while stopped holds its old generation until stopped.
    let slot = tx.window_slot().expect("slot");
    slot.visible(ts);
    audio.load(&WAV_BANK).expect("reload for loop");
    let loop_id = tx.start_loop(WAV_LOOP, Scope::App).expect("start loop");
    let (_, _, r_loop) = fake.drive_callback(ts, ts, true);
    assert_eq!(r_loop.active_voices, 1);
    ts += 3_000_000;

    // Hide window -> loop parks, then stop output (`Quiesced -> Stopped`).
    slot.hidden();
    let (_, _, r_park) = fake.drive_callback(ts, ts, true);
    assert!(r_park.is_silence);
    assert_eq!(r_park.active_voices, 0);
    ts += 3_000_000;

    assert!(fake.manual_begin_stop());
    let (_, _, _) = fake.drive_callback(ts, ts, true);
    assert_eq!(fake.run_state(), RunState::Quiesced);
    assert!(fake.manual_poll_stopping(false));
    assert_eq!(fake.run_state(), RunState::Stopped);
    ts += 3_000_000;

    // Unload while Stopped with the parked loop still referencing the old table.
    audio.unload(&WAV_BANK);
    assert_eq!(
        fake.retired_table_count(),
        1,
        "parked app loop must hold old generation even while output is Stopped"
    );

    // Stop the loop, restart once to remove the parked voice from AudioCore,
    // and verify the old generation is reclaimed.
    tx.stop_loop(loop_id);
    assert!(fake.manual_start());
    let (_, _, _) = fake.drive_callback(ts, ts, true);
    fake.reclaim_retired_banks();
    assert_eq!(fake.retired_table_count(), 0);
}

// ---------------------------------------------------------------------------
// AU-1b Test 4: Rate-change worker resamples while callbacks use old table;
// live loop and queued alert both play after restart at new rate
// ---------------------------------------------------------------------------

#[test]
fn rate_change_worker_resamples_concurrently_and_preserves_live_loop_and_queued_alert() {
    let entered_worker = Arc::new(Barrier::new(2));
    let release_worker = Arc::new(Barrier::new(2));

    let b_enter = Arc::clone(&entered_worker);
    let b_release = Arc::clone(&release_worker);
    let fake_cfg = FakeOutputConfig {
        sample_rate: 44_100,
        out_latency_ns: 0,
        initial_no_output: false,
        on_start: None,
        on_resample: Some(Arc::new(move |target_rate| {
            assert_eq!(target_rate, 48_000);
            b_enter.wait();
            b_release.wait();
        })),
        scripted_clock: None,
    };
    let cfg = AudioConfig {
        ring: 64,
        frames: 128,
        idle_tail: Duration::from_secs(5),
        ..Default::default()
    };
    let (audio, mut fake) = FakeOutput::open(cfg, fake_cfg).expect("open 44.1k");
    audio.load(&WAV_BANK).expect("load at 44.1k");

    let tx = audio.tx();
    let slot = tx.window_slot().expect("slot");
    slot.visible(0);
    let _loop_id = tx.start_loop(WAV_LOOP, Scope::App).expect("start loop");
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    // Drive a callback at 44.1 kHz to place the live app loop (DC ~0.5).
    let mut ts = 10_000_000_u64;
    let (l0, _, r0) = fake.drive_callback(ts, ts, true);
    assert!(!r0.is_silence);
    assert_eq!(r0.active_voices, 1);
    assert!(
        (l0[64] - 0.5).abs() < 0.02,
        "expected loop ~0.5, got {}",
        l0[64]
    );
    ts += 3_000_000;

    // Trigger asynchronous rate change 44.1 kHz -> 48 kHz; wait until the
    // background resample worker has started.
    let starts_before = audio.stats().starts;
    fake.request_rate_change(48_000);
    entered_worker.wait();

    // While the resample worker is blocked mid-work, the unit MUST stay at
    // 44.1 kHz and callbacks MUST keep placing and mixing from the old table!
    assert_eq!(fake.current_sample_rate(), 44_100);
    assert_eq!(fake.run_state(), RunState::Running);
    assert_eq!(tx.play(WAV_ALERT), Sent::Queued);
    let (l_mid, _, r_mid) = fake.drive_callback(ts, ts, true);
    assert_eq!(r_mid.drained, 1);
    assert_eq!(
        r_mid.active_voices, 2,
        "loop + alert active on old 44.1k table"
    );
    assert!(
        (l_mid[64] - 0.75).abs() < 0.05,
        "loop (0.5) + alert (0.25) = 0.75 while resampling, got {}",
        l_mid[64]
    );
    ts += 3_000_000;

    // Drain the mid-resample alert so only the live loop remains before swap.
    for _ in 0..6 {
        let _ = fake.drive_callback(ts, ts, true);
        ts += 3_000_000;
    }

    // Release the worker and queue a fresh alert across the swap!
    assert_eq!(tx.play(WAV_ALERT), Sent::Queued);
    release_worker.wait();

    assert!(
        reaches(|now| fake.wait_until_sample_rate(48_000, now)),
        "rate swap must complete to 48_000 Hz"
    );
    assert!(
        reaches(|now| fake.wait_until_state(RunState::Running, now)),
        "output must return to Running after forced restart"
    );
    assert!(
        audio.stats().starts > starts_before,
        "rate swap while Running must perform forced stop/start"
    );

    // First callback after restart at 48 kHz: BOTH the scaled live loop (0.5)
    // AND the queued alert (0.25) must play together (~0.75)!
    let (l_post, _, r_post) = fake.drive_callback(ts, ts, true);
    assert!(!r_post.is_silence);
    assert_eq!(
        r_post.drained, 1,
        "queued alert must survive rate-swap restart in the ring"
    );
    assert_eq!(
        r_post.active_voices, 2,
        "both the live loop and queued alert must be active after rate swap"
    );
    // Check an interior sample well past the resampler's boundary transient.
    assert!(
        (l_post[96] - 0.75).abs() < 0.05,
        "expected loop (0.5) + alert (0.25) ~= 0.75 after 48k swap, got {}",
        l_post[96]
    );

    // Old 44.1 kHz table is now unreferenced (both loop and alert use the 48k
    // table) and must be reclaimed cleanly.
    fake.reclaim_retired_banks();
    assert_eq!(
        fake.retired_table_count(),
        0,
        "old 44.1k table must be reclaimed once AudioCore rebinds voices to 48k"
    );
}

#[test]
fn resample_edge_cases_zero_rate_extreme_ratio_and_same_rate_duration_cap() {
    // Zero src_rate or dst_rate must never divide-by-zero panic.
    assert!(resample_channel(&[0.5; 16], 16, 0, 48_000).is_empty());
    assert!(resample_channel(&[0.5; 16], 16, 48_000, 0).is_empty());

    // Extreme downsampling ratio (384_000 -> 511 Hz) must fall back to direct
    // evaluation with bounded filter support rather than allocating a huge
    // polyphase table (209+ MiB).
    let extreme = resample_channel(&[0.5; 128], 8, 384_000, 511);
    assert_eq!(extreme.len(), 8);
    assert!(extreme.iter().all(|s| s.is_finite()));

    // Same-rate `resample_clip` must still enforce `MAX_CLIP_DURATION_SECS`
    // and reject sample rates above `MAX_SAMPLE_RATE` (384 kHz).
    let too_long =
        PcmClip::mono(vec![0.1; (48_000 * MAX_CLIP_DURATION_SECS as usize) + 1]).expect("clip");
    assert!(matches!(
        resample_clip(&too_long, 48_000, 48_000),
        Err(LoadError::ClipTooLong { .. })
    ));

    let small = PcmClip::mono(vec![0.1; 16]).expect("small clip");
    assert!(matches!(
        resample_clip(&small, 400_000, 48_000),
        Err(LoadError::UnsupportedFormat(_))
    ));
    assert!(matches!(
        resample_clip(&small, 48_000, 400_000),
        Err(LoadError::UnsupportedFormat(_))
    ));
}

#[test]
fn failed_rate_change_resample_settles_without_respawning_and_recovers_after_unload() {
    static BIG_BANK: SoundBank = SoundBank {
        name: "big-48k-bank",
        clips: &[
            Clip {
                name: "c0",
                wav: &[],
            },
            Clip {
                name: "c1",
                wav: &[],
            },
            Clip {
                name: "c2",
                wav: &[],
            },
        ],
    };

    let spawns = Arc::new(AtomicUsize::new(0));
    let spawns_hook = Arc::clone(&spawns);
    let (audio, fake) = FakeOutput::open(
        AudioConfig::default(),
        FakeOutputConfig {
            sample_rate: 48_000,
            on_resample: Some(Arc::new(move |_rate| {
                spawns_hook.fetch_add(1, Ordering::AcqRel);
            })),
            ..Default::default()
        },
    )
    .expect("open");

    // 3 stereo clips × 450_000 frames @ 48 kHz = 10.8 MiB (< 16 MiB cap).
    // Upsampling to 96 kHz doubles this to 21.6 MiB (> 16 MiB) -> BankTooLarge!
    let make_big_clip = || PcmClip::stereo(vec![0.1; 450_000], vec![0.1; 450_000]).expect("clip");
    audio
        .load_pcm(
            &BIG_BANK,
            vec![make_big_clip(), make_big_clip(), make_big_clip()],
        )
        .expect("10.8 MiB bank loads cleanly at 48 kHz");

    fake.request_rate_change(96_000);
    let _ = until(MUST_COME, || spawns.load(Ordering::Acquire) != 0);
    assert_eq!(spawns.load(Ordering::Acquire), 1);

    // Wait well past any spin-loop window: the failed resample MUST settle
    // cleanly without respawning a second worker thread.
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(
        spawns.load(Ordering::Acquire),
        1,
        "failed rate-change resample must settle instead of spin-respawning"
    );
    assert_eq!(fake.current_sample_rate(), 48_000);

    // Unloading the oversized bank changes `source_version`, allowing control
    // to re-arm and complete the pending 96 kHz swap cleanly.
    audio.unload(&BIG_BANK);
    assert!(
        reaches(|now| fake.wait_until_sample_rate(96_000, now)),
        "rate swap must recover once oversized bank is unloaded"
    );
    assert_eq!(spawns.load(Ordering::Acquire), 2);
}

#[test]
fn stale_rate_resample_does_not_interrupt_live_output() {
    static STALE_A: SoundBank = SoundBank {
        name: "stale-a",
        clips: &[Clip {
            name: "a",
            wav: &[],
        }],
    };
    static STALE_B: SoundBank = SoundBank {
        name: "stale-b",
        clips: &[Clip {
            name: "b",
            wav: &[],
        }],
    };

    let entered = Arc::new(Barrier::new(2));
    let release = Arc::new(Barrier::new(2));
    let calls = Arc::new(AtomicUsize::new(0));
    let e_hook = Arc::clone(&entered);
    let r_hook = Arc::clone(&release);
    let c_hook = Arc::clone(&calls);

    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 64,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            on_resample: Some(Arc::new(move |_| {
                if c_hook.fetch_add(1, Ordering::AcqRel) == 0 {
                    e_hook.wait();
                    r_hook.wait();
                }
            })),
            ..Default::default()
        },
    )
    .expect("open");

    audio
        .load_pcm(&STALE_A, vec![PcmClip::mono(vec![0.5; 256]).expect("a")])
        .expect("load a");
    audio.hold_warm(true);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    let stops_before = audio.stats().stops;

    fake.request_rate_change(96_000);
    entered.wait();

    // Mutate `source_version` while worker #1 is blocked in flight.
    audio
        .load_pcm(&STALE_B, vec![PcmClip::mono(vec![0.25; 256]).expect("b")])
        .expect("load b");
    release.wait();

    assert!(
        reaches(|now| fake.wait_until_sample_rate(96_000, now)),
        "rate swap must complete with fresh source snapshot"
    );
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));
    assert_eq!(
        calls.load(Ordering::Acquire),
        2,
        "stale snapshot must trigger one clean re-resample"
    );
    assert_eq!(
        audio.stats().stops - stops_before,
        1,
        "stale first resample must not stop/restart live output before committing the valid swap"
    );

    // Both banks are playable at 96 kHz.
    let tx = audio.tx();
    assert_eq!(tx.play(Sound::new(&STALE_B, 0)), Sent::Queued);
    let (l, _, res) = fake.drive_callback(10_000_000, 10_000_000, true);
    assert_eq!(res.drained, 1);
    assert!(l[32] > 0.15);
}

#[test]
fn load_pcm_concurrent_with_rate_swap_and_stopped_callback_gate() {
    static RACE_BANK: SoundBank = SoundBank {
        name: "load-pcm-race-bank",
        clips: &[Clip {
            name: "tone",
            wav: &[],
        }],
    };
    static OTHER_BANK: SoundBank = SoundBank {
        name: "load-pcm-other-bank",
        clips: &[Clip {
            name: "other",
            wav: &[],
        }],
    };

    // 1. Stopped `FakeOutput::drive_callback_into` must stay gated off while
    // stopped (never entering `AudioCore::render` during stopped reclamation).
    let (manual_audio, mut manual_fake) =
        FakeOutput::open_manual(AudioConfig::default(), FakeOutputConfig::default())
            .expect("manual open");
    manual_audio
        .load_pcm(&RACE_BANK, vec![PcmClip::mono(vec![0.5; 64]).expect("c")])
        .expect("load");
    let _ = manual_audio.tx().play(Sound::new(&RACE_BANK, 0));
    let mut l = vec![1.0_f32; 64];
    let mut r = vec![1.0_f32; 64];
    let res = manual_fake.drive_callback_into(1_000_000, 1_000_000, true, &mut l, &mut r);
    assert!(res.is_silence);
    assert_eq!(res.drained, 0);
    assert!(l.iter().all(|&s| s == 0.0));
    assert!(r.iter().all(|&s| s == 0.0));
    drop(manual_audio);

    // 2. Hammer `load_pcm` + `unload` while background IO drives callbacks and
    // triggers alternating 48 <-> 96 kHz rate swaps.
    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 64,
            idle_tail: Duration::from_secs(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            ..Default::default()
        },
    )
    .expect("open");

    audio
        .load_pcm(
            &OTHER_BANK,
            vec![PcmClip::mono(vec![0.25; 512]).expect("other")],
        )
        .expect("load other");
    audio.hold_warm(true);
    assert!(reaches(|now| fake.wait_until_state(RunState::Running, now)));

    let done = Arc::new(AtomicBool::new(false));
    let done_io = Arc::clone(&done);
    let io_thread = std::thread::spawn(move || {
        let mut left = vec![0.0_f32; 64];
        let mut right = vec![0.0_f32; 64];
        let mut ts = 1_000_000_u64;
        let mut step = 0_u32;
        while !done_io.load(Ordering::Acquire) {
            if step.is_multiple_of(20) {
                let target = if (step / 20).is_multiple_of(2) {
                    96_000
                } else {
                    48_000
                };
                fake.request_rate_change(target);
            }
            let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
            ts += 1_333_333;
            step = step.wrapping_add(1);
            std::thread::yield_now();
        }
        fake
    });

    for _ in 0..30 {
        let clip = PcmClip::mono(vec![0.5; 256]).expect("clip");
        audio.load_pcm(&RACE_BANK, vec![clip]).expect("load_pcm");
        let _ = audio.tx().play(Sound::new(&RACE_BANK, 0));
        audio.unload(&RACE_BANK);
    }

    done.store(true, Ordering::Release);
    let fake = io_thread.join().expect("io join");
    fake.request_rate_change(96_000);
    assert!(reaches(|now| fake.wait_until_sample_rate(96_000, now)));
    drop(audio);
    assert!(fake.is_disposed());
}

#[test]
fn concurrent_drive_callback_load_unload_across_starts_and_rate_swaps_never_races() {
    static STRESS_BANK: SoundBank = SoundBank {
        name: "stress-bank",
        clips: &[Clip {
            name: "click",
            wav: &[],
        }],
    };

    let (audio, mut fake) = FakeOutput::open(
        AudioConfig {
            frames: 64,
            idle_tail: Duration::from_millis(5),
            ..Default::default()
        },
        FakeOutputConfig {
            sample_rate: 48_000,
            ..Default::default()
        },
    )
    .expect("open");

    let tx = audio.tx();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_io = Arc::clone(&stop_flag);
    let io_handle = std::thread::spawn(move || {
        let mut left = vec![0.0_f32; 64];
        let mut right = vec![0.0_f32; 64];
        let mut ts = 10_000_000_u64;
        let mut step = 0_u32;
        while !stop_io.load(Ordering::Acquire) {
            if step.is_multiple_of(32) {
                let target = if (step / 32).is_multiple_of(2) {
                    96_000
                } else {
                    48_000
                };
                fake.request_rate_change(target);
            }
            let _ = fake.drive_callback_into(ts, ts, true, &mut left, &mut right);
            ts += 1_000_000;
            step = step.wrapping_add(1);
        }
        fake
    });

    // Rapidly hammer load/unload/play/hold_warm while IO thread hammers
    // `drive_callback_into` + rate changes across stopped/starting/running.
    for iter in 0..40_u32 {
        audio
            .load_pcm(
                &STRESS_BANK,
                vec![PcmClip::mono(vec![0.25; 128]).expect("stress clip")],
            )
            .expect("load");
        let _ = tx.play(Sound::new(&STRESS_BANK, 0));
        if iter.is_multiple_of(5) {
            audio.hold_warm(iter.is_multiple_of(10));
        }
        audio.unload(&STRESS_BANK);
        std::thread::yield_now();
    }

    stop_flag.store(true, Ordering::Release);
    let fake = io_handle.join().expect("io join");
    drop(audio);
    assert!(fake.is_disposed());
}
