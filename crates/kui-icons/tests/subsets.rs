//! The committed subsets and their licence. Each face's bytes and the
//! generated constants are pinned, so a font or a constant replaced without
//! its pin fails, and the licence is upstream's text, carried by the set.

use kui_icons::{LICENSE, PHOSPHOR, X};
use kui_types::catalog::CatalogId;
use kui_types::icon::IconWeight;

/// Each committed subset's SHA-256, as `tools/icons/subset.sh` prints it
/// (and `shasum -a 256` reads it).
const PINS: [(IconWeight, &str); 3] = [
    (
        IconWeight::Regular,
        "dfebb2965fcb66ee4114c776b724c85cc6da20ac4073d3d28b9dc921042b191e",
    ),
    (
        IconWeight::Bold,
        "df0792fc3e23ffc558a3ff76c464e2fd275632d673f807ce1e569a8d8fe3759d",
    ),
    (
        IconWeight::Fill,
        "67d5cd08997927f0a768cc22b362654be470bcca0f3810596d3b3054f90514af",
    ),
];

/// The SHA-256 of the generated `src/names.rs`, as the script prints it:
/// a constant or a code edited by hand fails.
const NAMES_PIN: &str = "bc0ebe8216a64d4dd4f8b0b6e4d3bb767eee39ceee42e394acaa807c2385852d";

/// The SHA-256 of the LICENSE file of @phosphor-icons/web 2.1.2, which
/// `tools/icons/subset.sh` also checks before it copies the file.
const LICENSE_PIN: &str = "687fbe52d0eb5c2353eca27a4037e889145ee0b584d3b1abf67581c4a4a4e47c";

#[test]
fn phosphor_checksums() {
    for (weight, pin) in PINS {
        // A weight this build does not link has no face (the test below).
        let Some(face) = PHOSPHOR.face(weight) else {
            continue;
        };
        assert_eq!(
            hex(&sha256(face)),
            pin,
            "{weight:?}: the face ({} bytes) is not the pinned subset; make it with \
             tools/icons/subset.sh and pin what the script prints",
            face.len()
        );
    }
    let names = include_str!("../src/names.rs");
    assert_eq!(
        hex(&sha256(names.as_bytes())),
        NAMES_PIN,
        "src/names.rs is not the pinned output of tools/icons/subset.sh"
    );
}

/// Each weight's face is linked exactly when its feature is on, and one at
/// least is (the crate does not build with none). The tests run with every
/// weight on (the crate's dev-dependency on itself), so this reads that
/// case; an app's build with fewer is read by F-1070's linked-size check.
#[test]
fn a_face_is_linked_by_its_weights_feature() {
    let linked = [
        (IconWeight::Regular, cfg!(feature = "regular")),
        (IconWeight::Bold, cfg!(feature = "bold")),
        (IconWeight::Fill, cfg!(feature = "fill")),
    ];
    for (weight, on) in linked {
        assert_eq!(PHOSPHOR.face(weight).is_some(), on, "{weight:?}");
    }
    assert!(linked.iter().any(|&(_, on)| on));
}

/// The crate links no weight by default, and the workspace's dependency on
/// it turns any default off, so each crate's own features decide the faces
/// an app links: with all three on by default, every crate that names one
/// weight, and an app's own plain line, would link all three.
#[test]
fn no_weight_is_on_by_default() {
    let own = include_str!("../Cargo.toml");
    let defaults: Vec<&str> = own
        .lines()
        .filter(|line| line.starts_with("default"))
        .collect();
    assert_eq!(defaults, ["default = []"]);
}

/// See [`no_weight_is_on_by_default`].
#[test]
fn the_workspace_turns_the_default_weights_off() {
    let manifest = include_str!("../../../Cargo.toml");
    let lines: Vec<&str> = manifest
        .lines()
        .filter(|line| line.starts_with("kui-icons"))
        .collect();
    assert_eq!(
        lines,
        ["kui-icons = { path = \"crates/kui-icons\", default-features = false }"]
    );
}

#[test]
fn licence_present() {
    assert_eq!(PHOSPHOR.licence, LICENSE);
    assert_eq!(hex(&sha256(LICENSE.as_bytes())), LICENSE_PIN);
    assert!(LICENSE.starts_with("MIT License\n"));
    assert!(LICENSE.contains("Copyright (c) 2020-2021 Phosphor Icons"));
    assert!(LICENSE.contains(
        "The above copyright notice and this permission notice shall be included in all\n\
         copies or substantial portions of the Software."
    ));
}

/// The set is the icon catalog's, with a TrueType face in every weight,
/// and its code table holds distinct private-use code points. The one icon
/// listed by its code point (the regular face's ligatures cannot spell a
/// one-letter name) has the code the bold and fill faces spell `x` with.
#[test]
fn the_set_names_distinct_private_use_code_points() {
    assert_eq!(PHOSPHOR.id, CatalogId::ICONS);
    for weight in [IconWeight::Regular, IconWeight::Bold, IconWeight::Fill] {
        // A weight this build does not link has no face (the test below).
        let Some(face) = PHOSPHOR.face(weight) else {
            continue;
        };
        assert_eq!(face[..4], [0, 1, 0, 0], "{weight:?}: not a TrueType face");
    }
    let codes = PHOSPHOR.codes;
    assert!(codes.iter().all(|code| (0xE000..=0xF8FF).contains(code)));
    let mut distinct = codes.to_vec();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), codes.len(), "two icons share a code point");
    assert_eq!(X.set, CatalogId::ICONS);
    assert_eq!(codes[usize::from(X.index)], 0xE4F6);
}

/// The hash checks itself against FIPS 180-2's vectors, and padding at
/// the block's edges (55 and 64 bytes).
#[test]
fn the_hash_is_sha_256() {
    let million = vec![b'a'; 1_000_000];
    let vectors: [(&[u8], &str); 6] = [
        (
            b"",
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            b"abc",
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq",
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            &[b'a'; 55],
            "9f4390f8d30c2dd92ec9f095b65e2b9ae9b0a925a5258e241c9f1e910f734318",
        ),
        (
            &[b'a'; 64],
            "ffe054fe7ae0cb6dc65c3af9b61d5209f439851db43d0ba5997337df154668eb",
        ),
        (
            &million,
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
    ];
    for (data, digest) in vectors {
        assert_eq!(hex(&sha256(data)), digest, "{} bytes", data.len());
    }
}

/// SHA-256 (FIPS 180-4) of `data`.
fn sha256(data: &[u8]) -> [u8; 32] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut state: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for block in message.chunks_exact(64) {
        let mut w = [0_u32; 64];
        for (word, bytes) in w.iter_mut().zip(block.chunks_exact(4)) {
            *word = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = (w[i - 16].wrapping_add(s0))
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        // `v` is a..h; each round shifts it one place and writes the new a
        // and e.
        let mut v = state;
        for (k, word) in K.iter().zip(w) {
            let s1 = v[4].rotate_right(6) ^ v[4].rotate_right(11) ^ v[4].rotate_right(25);
            let choice = (v[4] & v[5]) ^ (!v[4] & v[6]);
            let t1 = (v[7].wrapping_add(s1))
                .wrapping_add(choice)
                .wrapping_add(*k)
                .wrapping_add(word);
            let s0 = v[0].rotate_right(2) ^ v[0].rotate_right(13) ^ v[0].rotate_right(22);
            let majority = (v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]);
            v.rotate_right(1);
            v[0] = t1.wrapping_add(s0.wrapping_add(majority));
            v[4] = v[4].wrapping_add(t1);
        }
        for (h, x) in state.iter_mut().zip(v) {
            *h = h.wrapping_add(x);
        }
    }
    let mut digest = [0_u8; 32];
    for (bytes, word) in digest.chunks_exact_mut(4).zip(state) {
        bytes.copy_from_slice(&word.to_be_bytes());
    }
    digest
}

/// `bytes` as lowercase hex.
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}
