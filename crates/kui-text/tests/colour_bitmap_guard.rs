//! F-772's source guard: KUI locates and decodes colour bitmap glyphs
//! itself (kui-text's `color_glyph.rs`, `color_png.rs`), so no product
//! source asks swash's bitmap path for one, and no workspace crate's
//! product source rasters through cosmic-text's `SwashCache` (whose
//! `swash_image` asked swash for colour bitmaps). Tests may: swash stays
//! their oracle. Comments, string and char literals, `#[cfg(test)]` items
//! and the files of `#[cfg(test)]` modules are not product source.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// swash's bitmap entry points kui-text's product source must not name.
const SWASH_BITMAP: &[&str] = &[
    "scale_color_bitmap",
    "scale_bitmap",
    "Source::ColorBitmap",
    "Source::Bitmap",
    "color_strikes",
    "alpha_strikes",
    // Both bitmap sources take one, however `Source` is named.
    "StrikeWith",
    // swash's public strike proxy, which `color_strikes` and
    // `alpha_strikes` wrap: its strike count comes from the table. Its
    // two strike readers by name: swash's other `materialize_` calls
    // (font and glyph metrics) are not its bitmap path.
    "BitmapStrike",
    "materialize_alpha",
    "materialize_color",
];

/// cosmic-text's rasterizer, which no workspace crate's product source
/// may use.
const COSMIC_RASTER: &[&str] = &["SwashCache", "swash_image"];

/// `source` with comments and the contents of string and char literals
/// blanked to spaces (line breaks kept, so line numbers hold). Raw strings
/// (`r"…"`, `r#"…"#`, and the byte and C forms `br"…"`, `cr"…"`) are
/// blanked whole; a lifetime (`'a`) is code.
fn blank(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let keep = |out: &mut String, byte: u8| out.push(if byte == b'\n' { '\n' } else { ' ' });
    // Whether a token can start at `at`: no identifier character before it.
    let starts =
        |at: usize| at == 0 || !(bytes[at - 1].is_ascii_alphanumeric() || bytes[at - 1] == b'_');
    let mut i = 0;
    while i < bytes.len() {
        let rest = &bytes[i..];
        if rest.starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                keep(&mut out, bytes[i]);
                i += 1;
            }
        } else if rest.starts_with(b"/*") {
            let mut depth = 0;
            while i < bytes.len() {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    keep(&mut out, bytes[i]);
                    i += 1;
                }
            }
        } else if rest[0] == b'r'
            && rest.len() > 1
            && (rest[1] == b'"' || rest[1] == b'#')
            && (starts(i) || (matches!(bytes[i - 1], b'b' | b'c') && starts(i - 1)))
        {
            let hashes = rest[1..].iter().take_while(|&&b| b == b'#').count();
            if rest.get(1 + hashes) == Some(&b'"') {
                let close: Vec<u8> = std::iter::once(b'"')
                    .chain(std::iter::repeat_n(b'#', hashes))
                    .collect();
                let start = i + 2 + hashes;
                let end = bytes[start..]
                    .windows(close.len())
                    .position(|window| window == close.as_slice())
                    .map_or(bytes.len(), |at| start + at + close.len());
                for &byte in &bytes[i..end] {
                    keep(&mut out, byte);
                }
                i = end;
            } else {
                out.push('r');
                i += 1;
            }
        } else if rest[0] == b'"' {
            keep(&mut out, b'"');
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    keep(&mut out, bytes[i]);
                    i += 1;
                }
                keep(&mut out, bytes[i]);
                i += 1;
            }
            if i < bytes.len() {
                keep(&mut out, b'"');
                i += 1;
            }
        } else if rest[0] == b'\'' {
            // A char literal is 'x', '\x..' or a multi-byte char; anything
            // else is a lifetime or a label.
            let literal = if rest.get(1) == Some(&b'\\') {
                // The closing quote comes after the escaped character, so
                // '\'' is one literal.
                rest.get(3..)
                    .and_then(|tail| tail.iter().position(|&b| b == b'\''))
                    .map(|at| at + 4)
            } else {
                let width = std::str::from_utf8(&rest[1..rest.len().min(5)])
                    .ok()
                    .or_else(|| std::str::from_utf8(&rest[1..rest.len().min(4)]).ok())
                    .or_else(|| std::str::from_utf8(&rest[1..rest.len().min(3)]).ok())
                    .or_else(|| std::str::from_utf8(&rest[1..rest.len().min(2)]).ok())
                    .and_then(|text| text.chars().next())
                    .map_or(1, char::len_utf8);
                (rest.get(1 + width) == Some(&b'\'')).then_some(2 + width)
            };
            match literal {
                Some(len) => {
                    for &byte in &bytes[i..i + len] {
                        keep(&mut out, byte);
                    }
                    i += len;
                }
                None => {
                    out.push('\'');
                    i += 1;
                }
            }
        } else {
            let ch = source[i..].chars().next().expect("a char boundary");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

/// What [`product`] keeps of a file: its product lines, by number, and
/// the names of the out-of-line modules it declares under `#[cfg(test)]`.
struct Product {
    lines: Vec<(usize, String)>,
    test_modules: Vec<String>,
}

/// The product lines of `source` (already [`blank`]ed): every line but
/// the items under a `#[cfg(test)]` attribute (an item ending in `;` or
/// `,`, or one whose braces open on its first line, to their close).
fn product(source: &str) -> Product {
    let mut lines = Vec::new();
    let mut test_modules = Vec::new();
    let mut gated = false;
    let mut depth: usize = 0;
    for (number, line) in source.lines().enumerate() {
        let code = line.trim();
        if depth > 0 {
            for byte in code.bytes() {
                match byte {
                    b'{' => depth += 1,
                    b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            continue;
        }
        if code == "#[cfg(test)]" || code.starts_with("#[cfg(all(test") {
            gated = true;
            continue;
        }
        if gated {
            if code.is_empty() || code.starts_with("#[") {
                continue;
            }
            gated = false;
            let opens = code.bytes().filter(|&b| b == b'{').count();
            let closes = code.bytes().filter(|&b| b == b'}').count();
            if opens > 0 {
                depth = opens.saturating_sub(closes);
                continue;
            }
            if let Some(name) = code
                .trim_start_matches("pub(crate) ")
                .trim_start_matches("pub(super) ")
                .trim_start_matches("pub ")
                .strip_prefix("mod ")
                .and_then(|rest| rest.strip_suffix(';'))
            {
                test_modules.push(name.trim().to_owned());
            }
            continue;
        }
        lines.push((number + 1, line.to_owned()));
    }
    Product {
        lines,
        test_modules,
    }
}

/// Every `.rs` file under `dir`, recursively, sorted.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("a source folder") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The files of the modules `file` declares under `#[cfg(test)]`:
/// `name.rs` and `name/mod.rs` beside it (for `lib.rs`, `main.rs` and
/// `mod.rs`) or in the folder of its own name.
fn test_module_files(file: &Path, modules: &[String]) -> Vec<PathBuf> {
    let parent = file.parent().expect("a folder");
    let stem = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("");
    let dir = if matches!(stem, "lib" | "main" | "mod") {
        parent.to_path_buf()
    } else {
        parent.join(stem)
    };
    modules
        .iter()
        .flat_map(|name| {
            [
                dir.join(format!("{name}.rs")),
                dir.join(name).join("mod.rs"),
            ]
        })
        .collect()
}

/// `(file:line, name)` for each of `names` on a product line of the
/// sources under `src`: a test module's file, and its own test modules'
/// files, are skipped whole.
fn offences(src: &Path, names: &[&str]) -> Vec<String> {
    let files = rust_files(src);
    let mut sources = Vec::new();
    let mut tests = BTreeSet::new();
    for file in &files {
        let text = std::fs::read_to_string(file).expect("a source file");
        let product = product(&blank(&text));
        tests.extend(test_module_files(file, &product.test_modules));
        sources.push((file, product.lines));
    }
    let mut found = Vec::new();
    for (file, lines) in sources {
        // A file under a test module's folder is test code too.
        if tests
            .iter()
            .any(|test| file.starts_with(test.with_extension("")))
            || tests.contains(file)
        {
            continue;
        }
        for (number, line) in lines {
            for name in names {
                if line.contains(name) {
                    found.push(format!("{}:{number}: {name}", file.display()));
                }
            }
        }
    }
    found
}

/// The guard finds a name on a product line and nowhere else: not in a
/// comment, a string, a char literal's neighbour, a `#[cfg(test)]` item
/// or a test module's declaration. A raw byte or C string ending in a
/// backslash, and the char `'\''` before a char `'"'`, end where Rust
/// ends them (misread, each opens a string that hides the line after).
#[test]
fn the_guard_reads_product_lines_only() {
    let source = r##"
use swash::scale::Source;
// Source::ColorBitmap in a comment
/* Source::ColorBitmap in a block */
const NOTE: &str = "Source::ColorBitmap in a string";
const RAW: &str = r#"Source::ColorBitmap in a raw string"#;
const BRACE: char = '{';
const SEP: &[u8] = br"\";
fn bytes() -> Source { Source::ColorBitmap }
const PAIR: (char, char) = ('\'','"');
fn chars() -> Source { Source::ColorBitmap }
const C_SEP: &CStr = cr"\";
fn product<'a>(s: &'a str) -> Source { let _ = s; Source::ColorBitmap }
#[cfg(test)]
mod tests {
    fn oracle() { let _ = Source::ColorBitmap; let _ = '}'; }
}
#[cfg(test)]
mod corpus;
#[cfg(test)]
fn helper() { let _ = Source::ColorBitmap; }
fn after() -> SwashCache { todo!() }
"##;
    let product = product(&blank(source));
    let hits: Vec<_> = product
        .lines
        .iter()
        .filter(|(_, line)| line.contains("Source::ColorBitmap") || line.contains("SwashCache"))
        .map(|(number, _)| *number)
        .collect();
    assert_eq!(hits, [9, 11, 13, 22], "{:?}", product.lines);
    assert_eq!(product.test_modules, ["corpus"]);
}

/// The scans can find a name (the positive control): swash's colour
/// outline source, which kui-text's rasterizer and the vendored
/// cosmic-text's both ask for, is found in each, on a product line.
#[test]
fn the_scans_find_a_name_in_product_source() {
    let text = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let vendored = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/cosmic-text/src");
    for (src, file) in [(text, "raster.rs"), (vendored, "swash.rs")] {
        let found = offences(&src, &["Source::ColorOutline"]);
        let at = format!("{}:", src.join(file).display());
        assert!(
            found.iter().any(|hit| hit.starts_with(&at)),
            "{at} {found:?}"
        );
        // kui-text's colour tests name it too, in a test module's file.
        assert!(
            found.iter().all(|hit| !hit.contains("color_tests.rs")),
            "{found:?}"
        );
    }
}

/// kui-text's product source names none of swash's bitmap entry points.
#[test]
fn kui_text_asks_swash_for_no_colour_bitmap() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let found = offences(&src, SWASH_BITMAP);
    assert!(
        found.is_empty(),
        "swash's bitmap path in product source:\n{}",
        found.join("\n")
    );
}

/// The vendored cosmic-text's own rasterizer asks swash for no colour
/// bitmap either (`vendor/cosmic-text/KUI-PATCH.md`, F-772), so a fresh
/// copy of cosmic-text cannot put it back unseen.
#[test]
fn the_vendored_cosmic_text_asks_swash_for_no_colour_bitmap() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../vendor/cosmic-text/src");
    assert!(src.join("swash.rs").is_file(), "{}", src.display());
    let found = offences(&src, SWASH_BITMAP);
    assert!(
        found.is_empty(),
        "swash's bitmap path in vendored cosmic-text:\n{}",
        found.join("\n")
    );
}

/// No workspace crate's product source rasters through cosmic-text's
/// `SwashCache`, or names swash's bitmap entry points.
#[test]
fn no_crate_rasters_through_cosmic_text() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates folder");
    let mut found = Vec::new();
    let mut scanned = 0;
    for entry in std::fs::read_dir(crates).expect("the crates folder") {
        let path = entry.expect("an entry").path();
        let src = path.join("src");
        if src.is_dir() {
            let name = path
                .file_name()
                .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            let named = |hit: String| format!("{name}: {hit}");
            found.extend(offences(&src, COSMIC_RASTER).into_iter().map(named));
            // No crate reaches swash's bitmap path either (only kui-text
            // depends on swash today).
            found.extend(offences(&src, SWASH_BITMAP).into_iter().map(named));
            scanned += 1;
        }
    }
    assert!(scanned > 10, "only {scanned} crates found");
    assert!(
        found.is_empty(),
        "cosmic-text's rasterizer or swash's bitmap path in a crate's product \
         source:\n{}",
        found.join("\n")
    );
}
