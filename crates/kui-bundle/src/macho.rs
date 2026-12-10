//! The lowest macOS a built binary runs on, read from its Mach-O load
//! commands.
//!
//! That is `LC_BUILD_VERSION`'s `minos`, which the linker writes from the
//! deployment target (`MACOSX_DEPLOYMENT_TARGET`). The bundle's
//! `LSMinimumSystemVersion` is taken from it, so the two never disagree.

use std::fmt;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::Error;

/// `mach_header_64`'s magic, as its first four bytes read little-endian.
const MH_MAGIC_64: u32 = 0xfeed_facf;
/// A universal ("fat") file's magic, big-endian, with 32-bit slice offsets.
const FAT_MAGIC: u32 = 0xcafe_babe;
/// A universal file's magic, big-endian, with 64-bit slice offsets.
const FAT_MAGIC_64: u32 = 0xcafe_babf;
/// The size of `mach_header_64`; the load commands follow it.
const HEADER_64: u64 = 32;
/// `LC_BUILD_VERSION`: the platform, `minos` and the SDK.
const LC_BUILD_VERSION: u32 = 0x32;
/// `LC_VERSION_MIN_MACOSX`: the older form, for deployment targets below
/// 10.14 (the linker writes `LC_BUILD_VERSION` from 10.14 on).
const LC_VERSION_MIN_MACOSX: u32 = 0x24;
/// `PLATFORM_MACOS` in `LC_BUILD_VERSION`.
const PLATFORM_MACOS: u32 = 1;
/// The most slices a universal file is read for, and the most bytes of
/// load commands: far past any real binary, so a corrupt count cannot make
/// the tool allocate without bound.
const MAX_SLICES: u32 = 16;
const MAX_COMMANDS_SIZE: u32 = 16 << 20;

/// A macOS version, `major.minor.patch`, as Mach-O packs it
/// (`xxxx.yy.zz` in a `u32`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MacosVersion {
    pub major: u16,
    pub minor: u8,
    pub patch: u8,
}

impl MacosVersion {
    /// The version packed as Mach-O writes it: the major in the high 16
    /// bits, then the minor and the patch in a byte each.
    pub const fn from_packed(packed: u32) -> Self {
        Self {
            major: (packed >> 16) as u16,
            minor: ((packed >> 8) & 0xff) as u8,
            patch: (packed & 0xff) as u8,
        }
    }
}

/// `14.0`, or `14.2.1` when the patch is not 0: `LSMinimumSystemVersion`'s
/// form.
impl fmt::Display for MacosVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)?;
        if self.patch != 0 {
            write!(f, ".{}", self.patch)?;
        }
        Ok(())
    }
}

/// The lowest macOS the binary at `path` runs on: its `minos`, or, for a
/// universal binary, the highest of its slices' (each slice must run where
/// the bundle claims to).
pub fn minimum_macos(path: &Path) -> Result<MacosVersion, Error> {
    let what = || format!("reading the minimum macOS of {}", path.display());
    let mut file = File::open(path).map_err(|e| Error::io(what(), e))?;
    minimum_macos_in(&mut file).map_err(|detail| Error::Tool {
        what: what(),
        detail,
    })
}

/// [`minimum_macos`] on any seekable reader: the header, then each slice's
/// load commands, read where they lie.
pub fn minimum_macos_in(file: &mut (impl Read + Seek)) -> Result<MacosVersion, String> {
    let magic = read_at(file, 0, 4)?;
    let big = u32::from_be_bytes(word(&magic, 0));
    let wide = match big {
        FAT_MAGIC => false,
        FAT_MAGIC_64 => true,
        _ => return slice_minimum(file, 0),
    };
    let count = u32::from_be_bytes(word(&read_at(file, 4, 4)?, 0));
    if count == 0 || count > MAX_SLICES {
        return Err(format!(
            "a universal file with {count} slices (expected 1 to {MAX_SLICES})"
        ));
    }
    let entry = if wide { 32 } else { 20 };
    let mut highest: Option<MacosVersion> = None;
    for index in 0..u64::from(count) {
        let at = 8 + index * entry;
        let arch = read_at(file, at, usize::try_from(entry).unwrap_or(32))?;
        let offset = if wide {
            u64::from_be_bytes(arch[8..16].try_into().unwrap_or_default())
        } else {
            u64::from(u32::from_be_bytes(word(&arch, 8)))
        };
        let slice = slice_minimum(file, offset)?;
        highest = Some(highest.map_or(slice, |h| h.max(slice)));
    }
    highest.ok_or_else(|| "a universal file with no slice".to_owned())
}

/// The `minos` of the 64-bit Mach-O image at `offset`.
fn slice_minimum(file: &mut (impl Read + Seek), offset: u64) -> Result<MacosVersion, String> {
    let header = read_at(file, offset, 32)?;
    let magic = u32::from_le_bytes(word(&header, 0));
    if magic != MH_MAGIC_64 {
        return Err(format!(
            "not a 64-bit Mach-O executable (magic {magic:#010x} at byte {offset})"
        ));
    }
    let count = u32::from_le_bytes(word(&header, 16));
    let size = u32::from_le_bytes(word(&header, 20));
    if size > MAX_COMMANDS_SIZE {
        return Err(format!(
            "{size} bytes of load commands (more than any binary has)"
        ));
    }
    let commands = read_at(file, offset + HEADER_64, size as usize)?;
    let mut at = 0usize;
    let mut old_form = None;
    // Another platform's LC_BUILD_VERSION (a zippered binary may list more
    // than one): kept walking past, named only when no macOS one follows.
    let mut other_platform = None;
    for _ in 0..count {
        let (Some(cmd), Some(cmd_size)) = (
            commands
                .get(at..at + 4)
                .map(|b| u32::from_le_bytes(word(b, 0))),
            commands
                .get(at + 4..at + 8)
                .map(|b| u32::from_le_bytes(word(b, 0)) as usize),
        ) else {
            return Err("a load command runs past the load commands' size".to_owned());
        };
        if cmd_size < 8 || at + cmd_size > commands.len() {
            return Err(format!("a load command of {cmd_size} bytes at {at}"));
        }
        let body = &commands[at..at + cmd_size];
        match cmd {
            LC_BUILD_VERSION if body.len() >= 16 => {
                let platform = u32::from_le_bytes(word(body, 8));
                if platform == PLATFORM_MACOS {
                    return Ok(MacosVersion::from_packed(u32::from_le_bytes(word(
                        body, 12,
                    ))));
                }
                other_platform.get_or_insert(platform);
            }
            LC_VERSION_MIN_MACOSX if body.len() >= 12 => {
                old_form = Some(MacosVersion::from_packed(u32::from_le_bytes(word(body, 8))));
            }
            _ => {}
        }
        at += cmd_size;
    }
    if let Some(platform) = other_platform {
        return Err(format!(
            "built for platform {platform} in LC_BUILD_VERSION, not macOS ({PLATFORM_MACOS})"
        ));
    }
    old_form.ok_or_else(|| {
        "no LC_BUILD_VERSION or LC_VERSION_MIN_MACOSX load command: no minimum macOS".to_owned()
    })
}

/// The four bytes at `at` (zeros past the end; callers check lengths).
fn word(bytes: &[u8], at: usize) -> [u8; 4] {
    bytes
        .get(at..at + 4)
        .and_then(|b| b.try_into().ok())
        .unwrap_or_default()
}

/// `len` bytes at `offset`; a short file is an error, never zeros.
fn read_at(file: &mut (impl Read + Seek), offset: u64, len: usize) -> Result<Vec<u8>, String> {
    let mut bytes = vec![0; len];
    file.seek(SeekFrom::Start(offset))
        .and_then(|_| file.read_exact(&mut bytes))
        .map_err(|e| format!("reading {len} bytes at byte {offset}: {e}"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{MacosVersion, minimum_macos_in};

    fn le(value: u32) -> [u8; 4] {
        value.to_le_bytes()
    }

    /// A thin 64-bit image with `commands` (each a whole load command).
    fn image(commands: &[Vec<u8>]) -> Vec<u8> {
        let size: usize = commands.iter().map(Vec::len).sum();
        let mut bytes = Vec::new();
        bytes.extend(le(0xfeed_facf));
        bytes.extend(le(0x0100_000c)); // arm64
        bytes.extend(le(0));
        bytes.extend(le(2)); // MH_EXECUTE
        bytes.extend(le(u32::try_from(commands.len()).unwrap()));
        bytes.extend(le(u32::try_from(size).unwrap()));
        bytes.extend(le(0));
        bytes.extend(le(0));
        for command in commands {
            bytes.extend(command);
        }
        bytes
    }

    fn build_version(platform: u32, minos: u32) -> Vec<u8> {
        [
            le(0x32),
            le(24),
            le(platform),
            le(minos),
            le(0x000f_0000),
            le(0),
        ]
        .concat()
    }

    fn version_min(version: u32) -> Vec<u8> {
        [le(0x24), le(16), le(version), le(0)].concat()
    }

    fn other(cmd: u32, size: u32) -> Vec<u8> {
        let mut bytes = [le(cmd), le(size)].concat();
        bytes.resize(size as usize, 0);
        bytes
    }

    fn read(bytes: &[u8]) -> Result<MacosVersion, String> {
        minimum_macos_in(&mut Cursor::new(bytes))
    }

    const V15: MacosVersion = MacosVersion {
        major: 15,
        minor: 0,
        patch: 0,
    };

    /// `minos` after other commands, packed `xxxx.yy.zz`; the older
    /// command when no `LC_BUILD_VERSION` is there; `LC_BUILD_VERSION`
    /// wins over it.
    #[test]
    fn reads_minos_from_the_load_commands() {
        let bytes = image(&[other(0x19, 72), build_version(1, 0x000f_0000)]);
        assert_eq!(read(&bytes), Ok(V15));
        let bytes = image(&[build_version(1, 0x000e_0201)]);
        let version = read(&bytes).unwrap();
        assert_eq!(
            version,
            MacosVersion {
                major: 14,
                minor: 2,
                patch: 1
            }
        );
        assert_eq!(version.to_string(), "14.2.1");
        assert_eq!(V15.to_string(), "15.0");
        assert_eq!(
            read(&image(&[version_min(0x000a_0d00)]))
                .unwrap()
                .to_string(),
            "10.13"
        );
        assert_eq!(
            read(&image(&[
                version_min(0x000a_0d00),
                build_version(1, 0x000f_0000)
            ])),
            Ok(V15)
        );
        // Another platform's LC_BUILD_VERSION ahead of macOS's (a
        // zippered binary's order may vary): the macOS one is read.
        assert_eq!(
            read(&image(&[
                build_version(6, 0x0011_0000),
                build_version(1, 0x000f_0000)
            ])),
            Ok(V15)
        );
    }

    /// A universal file: each slice read where its offset says; the
    /// highest `minos` wins.
    #[test]
    fn a_universal_file_gives_its_highest_slice() {
        let low = image(&[build_version(1, 0x000e_0000)]);
        let high = image(&[build_version(1, 0x000f_0000)]);
        for wide in [false, true] {
            let entry = if wide { 32 } else { 20 };
            let first = 8 + 2 * entry;
            let second = first + low.len();
            let mut bytes = Vec::new();
            bytes.extend((if wide { 0xcafe_babf_u32 } else { 0xcafe_babe }).to_be_bytes());
            bytes.extend(2u32.to_be_bytes());
            for (offset, len) in [(first, low.len()), (second, high.len())] {
                bytes.extend(0x0100_000c_u32.to_be_bytes());
                bytes.extend(0u32.to_be_bytes());
                if wide {
                    bytes.extend((offset as u64).to_be_bytes());
                    bytes.extend((len as u64).to_be_bytes());
                    bytes.extend(0u32.to_be_bytes());
                    bytes.extend(0u32.to_be_bytes());
                } else {
                    bytes.extend(u32::try_from(offset).unwrap().to_be_bytes());
                    bytes.extend(u32::try_from(len).unwrap().to_be_bytes());
                    bytes.extend(0u32.to_be_bytes());
                }
            }
            bytes.extend(&low);
            bytes.extend(&high);
            assert_eq!(read(&bytes), Ok(V15), "wide: {wide}");
        }
    }

    /// Each malformed input is an error naming what is wrong, never a
    /// version.
    #[test]
    fn names_what_is_wrong_with_a_file() {
        let cases: [(Vec<u8>, &str); 6] = [
            (
                b"#!/bin/sh\n echo hi\n this is a script".to_vec(),
                "not a 64-bit Mach-O",
            ),
            (vec![0xcf, 0xfa], "reading 4 bytes at byte 0"),
            (image(&[other(0x19, 72)]), "no LC_BUILD_VERSION"),
            (image(&[build_version(2, 0x0011_0000)]), "platform 2"),
            (
                image(&[[le(0x19), le(4)].concat()]),
                "a load command of 4 bytes",
            ),
            (
                [0xcafe_babe_u32.to_be_bytes(), 0u32.to_be_bytes()].concat(),
                "0 slices",
            ),
        ];
        for (bytes, expected) in cases {
            let error = read(&bytes).expect_err(expected);
            assert!(error.contains(expected), "{error} (wanted {expected})");
        }
        // The load commands' size past the file's end.
        let mut short = image(&[build_version(1, 0x000f_0000)]);
        short.truncate(40);
        assert!(
            read(&short)
                .unwrap_err()
                .contains("reading 24 bytes at byte 32")
        );
    }

    /// This test's own binary, built in KUI's workspace, reads as KUI's
    /// floor (the workspace's deployment target).
    #[cfg(target_os = "macos")]
    #[test]
    fn this_test_binary_reads_as_the_workspaces_deployment_target() {
        let me = std::env::current_exe().expect("this test's path");
        let version = super::minimum_macos(&me).expect("a Mach-O");
        assert_eq!(version.to_string(), crate::template::MINIMUM_MACOS);
    }
}
