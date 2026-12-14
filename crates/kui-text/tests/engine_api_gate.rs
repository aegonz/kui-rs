//! kui-text's public API names no lock, and the owned engine's code holds
//! none.
//!
//! The owned engine is lock-free by construction: no `Mutex`, `RwLock` or
//! `Arc<Mutex<..>>` crosses its API. This gate reads every `.rs` file under
//! `src/`, drops comments and `#[cfg(test)]` modules, and fails when one
//! of these names a lock: a `pub` item, field, method or
//! re-export (its signature, not its body); an `impl` header; the items of
//! a `pub trait`, a `pub enum` or a trait `impl` (their bodies dropped);
//! a type alias of any visibility; a `use` that renames a lock. It reads
//! `pub` items of private modules too. The scan is textual: it catches the
//! spellings its own test lists, and a new spelling belongs there. A `//`
//! or an unbalanced brace inside a string or char literal confuses it, and
//! so does `TextEngine` under another name (`use .. as`) or an `impl`
//! header wrapped before `TextEngine`. Nothing is allowlisted.

use std::fs;
use std::path::{Path, PathBuf};

const LOCKS: &[&str] = &["Mutex", "RwLock"];

#[test]
fn the_engine_api_names_no_lock() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_files(&src, &mut files);
    files.sort();
    assert!(!files.is_empty(), "no Rust files under {}", src.display());
    let mut found = Vec::new();
    for file in &files {
        let name = file
            .strip_prefix(&src)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let body = fs::read_to_string(file).unwrap_or_else(|error| panic!("{name}: {error}"));
        for (item, signature) in items_naming_a_lock(&body) {
            found.push(format!("{name}: {item}: {signature}"));
        }
    }
    assert!(
        found.is_empty(),
        "{} public item(s) name a lock; the engine's API must not:\n{}",
        found.len(),
        found.join("\n")
    );
}

/// The owned engine's own files, and the files its hits and misses run
/// (the shape cache, the key, the fit rule, the buffer, the ledger, the
/// shape counter, the separator guard, the glyph keys, the icon tables a
/// paint reads): none may hold a lock, an atomic or a clock read anywhere
/// outside its tests. The scan is per file: a lock reached through a call
/// into another module is not seen.
///
/// One module is reached on purpose: `numeric/table.rs`, where the
/// numeric tables are published. At frame start the engine makes one
/// atomic load there, and takes the board's lock only by `try_lock`, so
/// no frame waits on it; declaring a numeric style at prewarm locks the
/// board and may start the proof's thread. A raster thread's faces
/// (`raster_faces.rs`) are held to the same words.
const ENGINE_FILES: &[&str] = &[
    "buffer_cache.rs",
    "counters.rs",
    "engine.rs",
    "glyph_bounds.rs",
    "glyph_key.rs",
    "icons.rs",
    "library.rs",
    "match_ledger.rs",
    "raster.rs",
    "raster_faces.rs",
    "separators.rs",
    "shape_cache.rs",
    "text_buffer.rs",
    "text_key.rs",
];

/// Lock, atomic and clock spellings.
const ENGINE_FORBIDDEN: &[&str] = &[
    "Mutex",
    "RwLock",
    "Condvar",
    "OnceLock",
    "LazyLock",
    ".lock()",
    "Atomic",
    "atomic::",
    "Instant",
    "SystemTime",
    "clock_gettime",
    "mach_absolute_time",
];

#[test]
fn the_engine_holds_no_lock_atomic_or_clock() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut hits = Vec::new();
    for name in ENGINE_FILES {
        let body =
            fs::read_to_string(src.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        hits.extend(
            forbidden_lines(&body)
                .into_iter()
                .map(|line| format!("{name}: {line}")),
        );
    }
    assert!(
        hits.is_empty(),
        "the owned engine takes no lock, touches no atomic and reads no clock:\n{}",
        hits.join("\n")
    );
}

/// The engine's start-up files, each with the words of
/// [`ENGINE_FORBIDDEN`] it may use outside its tests: they read the clock
/// to time start-up, the library build hands its result over through a
/// once-cell, and a library's face-table tag comes from a process-wide
/// counter, taken once, when a library is built. None takes a
/// lock. `prewarm.rs` may read the clock anywhere in the file, so it
/// holds start-up methods only: a frame-path method belongs in
/// `engine.rs`.
const START_UP_FILES: &[(&str, &[&str])] = &[
    ("prewarm.rs", &["Instant"]),
    ("builder.rs", &["Instant", "OnceLock"]),
    ("face_table.rs", &["Atomic", "atomic::"]),
];

/// The files that may hold `impl TextEngine`: the engine's own, held to
/// [`ENGINE_FORBIDDEN`] whole, and prewarm, held to its own words. A
/// method anywhere else would escape the per-file scan.
const ENGINE_IMPL_FILES: &[&str] = &["engine.rs", "prewarm.rs"];

#[test]
fn start_up_code_reads_the_clock_and_takes_no_lock() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut hits = Vec::new();
    for (name, allowed) in START_UP_FILES {
        let body =
            fs::read_to_string(src.join(name)).unwrap_or_else(|error| panic!("{name}: {error}"));
        hits.extend(
            forbidden_lines_except(&body, allowed)
                .into_iter()
                .map(|line| format!("{name}: {line}")),
        );
    }
    assert!(
        hits.is_empty(),
        "start-up code takes no lock, and touches only its allowed words:\n{}",
        hits.join("\n")
    );
}

#[test]
fn only_the_engine_and_prewarm_implement_the_engine() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    collect_rust_files(&src, &mut files);
    let mut found = Vec::new();
    for file in &files {
        let name = file
            .strip_prefix(&src)
            .unwrap_or(file)
            .to_string_lossy()
            .replace('\\', "/");
        let body = fs::read_to_string(file).unwrap_or_else(|error| panic!("{name}: {error}"));
        if implements_the_engine(&body) {
            found.push(name);
        }
    }
    found.sort();
    let mut expected: Vec<_> = ENGINE_IMPL_FILES.iter().map(ToString::to_string).collect();
    expected.sort();
    assert_eq!(found, expected, "files holding `impl TextEngine`");
}

/// A built font library is frozen (F-329): `library.rs`, outside its
/// tests, has no method taking `&mut self`, so nothing loads a font into a
/// library or changes it after it is built. The library's `compile_fail`
/// example refuses `load_font` by name; this refuses any name.
#[test]
fn a_built_font_library_has_no_mut_method() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/library.rs");
    let body = fs::read_to_string(&path).unwrap_or_else(|error| panic!("library.rs: {error}"));
    let hits = mut_self_lines(&body);
    assert!(
        hits.is_empty(),
        "a font library changes after it is built:\n{}",
        hits.join("\n")
    );
}

/// The lines of `source`, outside comments and `#[cfg(test)]` modules, that
/// take `self` mutably.
fn mut_self_lines(source: &str) -> Vec<String> {
    public_code(source)
        .lines()
        .filter(|line| line.contains("&mut self") || line.contains("&mut Self"))
        .map(|line| line.trim().to_owned())
        .collect()
}

#[test]
fn a_mut_method_is_found() {
    let source = "\
impl FontLibrary {
    pub fn add_face(&mut self, data: &[u8]) -> usize { 0 }
    pub(crate) fn grow(self: &mut Self) {}
    pub fn face_count(&self) -> usize { 0 }
    // pub fn commented(&mut self) {}
}
#[cfg(test)]
mod tests {
    fn helper(library: &mut FontLibrary) { library.touch(&mut self); }
}
";
    assert_eq!(mut_self_lines(source).len(), 2);
}

#[test]
fn start_up_words_and_engine_impls_are_found() {
    let source = "\
static BUILT: OnceLock<u8> = OnceLock::new();
fn lap() -> Instant { Instant::now() }
static HITS: AtomicU64 = AtomicU64::new(0);
let guard = shared.lock();
impl TextEngine {
impl<'a> std::fmt::Debug for TextEngine {
#[cfg(test)]
mod tests {
    impl TextEngine {}
}
";
    assert_eq!(
        forbidden_lines_except(source, &["Instant", "OnceLock"]).len(),
        2
    );
    assert_eq!(forbidden_lines_except(source, &[]).len(), 4);
    assert!(implements_the_engine(source));
    assert!(!implements_the_engine(
        "fn engine(engine: &TextEngine) {}\n"
    ));
    assert!(!implements_the_engine(
        "#[cfg(test)]\nmod tests {\n    impl TextEngine {}\n}\n"
    ));
    assert!(implements_the_engine(
        "unsafe impl Send for TextEngine {}\n"
    ));
}

#[test]
fn engine_code_that_locks_is_found() {
    let source = "\
struct ShapeCache {
    map: parking_lot::Mutex<u8>,
}
fn tick() { let now = std::time::Instant::now(); }
static HITS: std::sync::atomic::AtomicU64 = AtomicU64::new(0);
let guard = shared.lock();
static ONCE: OnceLock<u8> = OnceLock::new();
static LAZY: LazyLock<u8> = LazyLock::new(|| 0);
use std::time::Instant as Clock;
use std::sync::atomic::*;
let read = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut now) };
let ticks = unsafe { mach_absolute_time() };
// a Mutex in a comment
#[cfg(test)]
mod tests {
    fn helper(system: &Mutex<u8>) {}
}
";
    assert_eq!(forbidden_lines(source).len(), 10);
}

#[test]
fn a_lock_is_found_in_every_public_spelling() {
    let source = "\
pub struct Shared {
    pub inner: Arc<Mutex<FontSystem>>,
    private: Mutex<u8>,
}
impl Shared {
    pub fn handle(&self) -> Arc<parking_lot::RwLock<u8>> {
        todo!()
    }
    pub fn guard(
        &self,
        system: &std::sync::Mutex<u8>,
    ) -> u8 {
        0
    }
    pub fn key(&self, seed: [u8; 16]) -> Arc<Mutex<u8>> {
        todo!()
    }
    pub fn generic<const N: usize>(x: Foo<{ N }>) -> Mutex<u8> {
        todo!()
    }
    pub(crate) fn hidden(&self) -> Mutex<u8> {
        todo!()
    }
    fn private(&self) -> Mutex<u8> {
        todo!()
    }
}
pub type Alias = Arc<Mutex<u8>>;
pub use std::sync::RwLock;
pub use parking_lot::{
    Mutex,
    Once,
};
impl From<Mutex<u8>> for Shared {}
// pub fn commented(&self) -> Mutex<u8>
/// pub fn documented(&self) -> Mutex<u8>
pub fn free() -> u8 { let lock = Mutex::new(0); 0 }
pub fn iter(&self) -> impl Iterator<Item = u8> + '_ { todo!() }
pub enum Message {
    Plain(u8),
    Locked(Arc<Mutex<u8>>),
}
pub enum Event {
    Plain(u8),
    Locked {
        inner: Arc<Mutex<u8>>,
    },
}
pub trait Locking {
    fn lock(&self) -> &Mutex<u8>;
}
pub trait Counting {
    fn count(&self) -> u8 { let lock = Mutex::new(0); 0 }
}
impl Deref for Engine {
    type Target = Mutex<u8>;
    fn deref(&self) -> &Mutex<u8> {
        todo!()
    }
}
impl Default for Engine {
    fn default() -> Self { let lock = Mutex::new(0); todo!() }
}
unsafe impl<T> Sync for Holder<Mutex<T>> {}
type SharedFonts = Arc<Mutex<u8>>;
pub(crate) type CrateFonts = RwLock<u8>;
use std::sync::Mutex as Lock;
use std::sync::{Arc, Mutex};
use parking_lot::{Once, RwLock as Shared};
pub struct Tuple(pub Arc<Mutex<u8>>);
pub mod internal {
    pub fn seam(system: &Mutex<u8>) {}
}
#[cfg(test)]
#[allow(dead_code)]
mod tests {
    pub fn helper(system: &Mutex<u8>) {}
}
";
    let items: Vec<String> = items_naming_a_lock(source)
        .into_iter()
        .map(|(item, _)| item)
        .collect();
    assert_eq!(
        items,
        [
            "inner",
            "handle",
            "guard",
            "key",
            "generic",
            "Alias",
            "use std::sync::RwLock",
            "use parking_lot::{ Mutex, Once, }",
            "impl From<Mutex<u8>> for Shared",
            "Message",
            "Event",
            "Locking",
            "impl Deref for Engine",
            "unsafe impl<T> Sync for Holder<Mutex<T>>",
            "SharedFonts",
            "CrateFonts",
            "use std::sync::Mutex as Lock",
            "use parking_lot::{Once, RwLock as Shared}",
            "Tuple",
            "seam",
        ]
    );
}

/// What a scanned item begins with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    /// `pub ` and the item, field or re-export after it.
    Pub,
    /// An `impl` header at the start of a line.
    Impl,
    /// A `type` or `use` at the start of a line, of any visibility.
    Alias,
}

/// Words that open an item rather than name a field.
const ITEM_KEYWORDS: &[&str] = &[
    "fn", "struct", "enum", "type", "trait", "static", "const", "unsafe", "async", "extern", "use",
    "mod", "impl",
];

/// Words skipped when reading an item's name.
const NAME_SKIP: &[&str] = &[
    "pub", "crate", "super", "self", "in", "fn", "struct", "enum", "type", "trait", "static",
    "const", "unsafe", "async", "extern", "mut",
];

/// `(item, signature)` for each scanned item in `source` that names a lock,
/// in source order.
fn items_naming_a_lock(source: &str) -> Vec<(String, String)> {
    let code = public_code(source);
    let bytes = code.as_bytes();
    let mut starts: Vec<(usize, Start)> = code
        .match_indices("pub ")
        .filter(|(at, _)| *at == 0 || !is_ident(bytes[at - 1]))
        .map(|(at, _)| (at, Start::Pub))
        .collect();
    // An `impl` header starts its line: one inside a signature
    // (`-> impl Iterator`) belongs to that signature.
    let mut line_start = 0;
    for line in code.split_inclusive('\n') {
        let rest = line.trim_start();
        let at = line_start + line.len() - rest.len();
        let unrestricted = without_restricted_visibility(rest);
        if starts_with_word(rest.strip_prefix("unsafe ").unwrap_or(rest), "impl") {
            starts.push((at, Start::Impl));
        } else if starts_with_word(unrestricted, "type") || starts_with_word(unrestricted, "use") {
            starts.push((at, Start::Alias));
        }
        line_start += line.len();
    }
    starts.sort_unstable_by_key(|(at, _)| *at);
    let mut covered = 0;
    let mut hits = Vec::new();
    for (at, start) in starts {
        // A `pub` inside a scanned signature (a tuple struct's field) or a
        // line inside a kept body is part of that item.
        if at < covered {
            continue;
        }
        let (signature, length) = signature_at(&code[at..], start);
        covered = at + length;
        let is_use =
            start == Start::Alias && without_restricted_visibility(&signature).starts_with("use");
        let hit = if is_use {
            renames_a_lock(&signature)
        } else {
            LOCKS.iter().any(|lock| signature.contains(lock))
        };
        if hit {
            hits.push((item_name(&signature, start), signature));
        }
    }
    hits
}

/// `source` without comments and `#[cfg(test)]` modules. Top-level
/// modules end at a line holding only `}`, as rustfmt writes them.
fn public_code(source: &str) -> String {
    let mut code = String::new();
    let mut skipping = false;
    let mut cfg_test = false;
    for line in source.lines() {
        if skipping {
            skipping = line != "}";
            continue;
        }
        let line = line.split("//").next().unwrap_or_default();
        if line.trim() == "#[cfg(test)]" {
            cfg_test = true;
            continue;
        }
        if cfg_test && line.trim_start().starts_with("#[") {
            continue;
        }
        let module =
            line.starts_with("mod ") || (line.starts_with("pub") && line.contains(" mod "));
        if module && line.ends_with('{') && cfg_test {
            skipping = true;
            cfg_test = false;
            continue;
        }
        cfg_test = false;
        code.push_str(line);
        code.push('\n');
    }
    code
}

/// The lines of `source`, outside comments and `#[cfg(test)]` modules, that
/// name a lock, an atomic or a clock.
fn forbidden_lines(source: &str) -> Vec<String> {
    forbidden_lines_except(source, &[])
}

/// [`forbidden_lines`], less the words in `allowed`.
fn forbidden_lines_except(source: &str, allowed: &[&str]) -> Vec<String> {
    public_code(source)
        .lines()
        .filter(|line| {
            ENGINE_FORBIDDEN
                .iter()
                .filter(|word| !allowed.contains(word))
                .any(|word| line.contains(word))
        })
        .map(|line| line.trim().to_owned())
        .collect()
}

/// Whether `source`, outside comments and `#[cfg(test)]` modules, holds an
/// `impl` of `TextEngine`, inherent or of a trait.
fn implements_the_engine(source: &str) -> bool {
    public_code(source).lines().any(|line| {
        let line = line.trim_start();
        let line = line.strip_prefix("unsafe ").unwrap_or(line);
        starts_with_word(line, "impl")
            && line
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == "TextEngine")
    })
}

/// The signature starting at `code`, and how many bytes it spans: an item
/// up to its body or `;`, a field up to the `,` or `}` that ends it, at
/// bracket depth 0 (a `use` up to its `;`). A `pub enum` keeps its body
/// whole; a `pub trait` or a trait `impl` keeps its body with the bodies
/// of the functions in it dropped.
fn signature_at(code: &str, start: Start) -> (String, usize) {
    let bytes = code.as_bytes();
    let head: Vec<&str> = code.split_whitespace().take(3).collect();
    let first = head.iter().find(|word| **word != "pub").map_or("", |word| {
        word.split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or("")
    });
    let is_field = start == Start::Pub && !ITEM_KEYWORDS.contains(&first);
    let is_enum = start == Start::Pub && head.contains(&"enum");
    let keeps_body = is_enum || (start == Start::Pub && head.contains(&"trait"));
    // A `use` list's braces are brackets: `pub use a::{b, c};` ends at `;`.
    let is_use = head.contains(&"use");
    let mut signature = String::new();
    let mut segment = 0;
    let mut depth = 0usize;
    let mut in_body = false;
    let mut index = 0;
    let end = loop {
        let Some(&byte) = bytes.get(index) else {
            break code.len();
        };
        // `->` and `=>` hold no bracket.
        if matches!(byte, b'-' | b'=') && bytes.get(index + 1) == Some(&b'>') {
            index += 2;
            continue;
        }
        match byte {
            b'(' | b'[' => depth += 1,
            b'{' if is_use => depth += 1,
            b'}' if is_use => depth = depth.saturating_sub(1),
            // A generic list follows a name or `::`; `a < b` is no bracket.
            b'<' if index > 0 && (is_ident(bytes[index - 1]) || bytes[index - 1] == b':') => {
                depth += 1;
            }
            b')' | b']' | b'>' => depth = depth.saturating_sub(1),
            // A struct-like variant's fields are the enum's API.
            b'{' if in_body && is_enum => depth += 1,
            b'}' if in_body && is_enum && depth > 0 => depth -= 1,
            b'{' if depth == 0 && in_body => {
                // A function body inside a kept body: code, not API.
                signature.push_str(&code[segment..index]);
                signature.push_str("{..}");
                index = after_block(bytes, index);
                segment = index;
                continue;
            }
            b'{' if depth == 0 => {
                let trait_impl = start == Start::Impl
                    && code[..index].split_whitespace().any(|word| word == "for");
                if !(keeps_body || trait_impl) {
                    break index;
                }
                in_body = true;
            }
            b'}' if depth == 0 && in_body => break index + 1,
            b';' if depth == 0 && !in_body => break index,
            b',' | b'}' if depth == 0 && is_field => break index,
            _ => {}
        }
        index += 1;
    };
    signature.push_str(&code[segment..end]);
    (
        signature.split_whitespace().collect::<Vec<_>>().join(" "),
        end,
    )
}

/// The index just past the `}` that closes the `{` at `open`.
fn after_block(bytes: &[u8], open: usize) -> usize {
    let mut braces = 0usize;
    for (index, byte) in bytes.iter().enumerate().skip(open) {
        match byte {
            b'{' => braces += 1,
            b'}' => {
                braces -= 1;
                if braces == 0 {
                    return index + 1;
                }
            }
            _ => {}
        }
    }
    bytes.len()
}

/// Whether a `use` renames a lock (`Mutex as Lock`), which hides its name
/// from every later signature.
fn renames_a_lock(signature: &str) -> bool {
    LOCKS.iter().any(|lock| {
        signature.match_indices(lock).any(|(at, _)| {
            signature[at..]
                .trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')
                .starts_with(" as ")
        })
    })
}

/// The item's name: the identifier after its keywords, a field's name, or
/// the whole header of a `use` or `impl`.
fn item_name(signature: &str, start: Start) -> String {
    let header = signature.split(" {").next().unwrap_or(signature).trim();
    let unrestricted = without_restricted_visibility(header.trim_start_matches("pub "));
    if start == Start::Impl || unrestricted.starts_with("use ") {
        return unrestricted.to_owned();
    }
    header
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find(|word| !word.is_empty() && !NAME_SKIP.contains(word))
        .unwrap_or_default()
        .to_owned()
}

/// `line` without a leading `pub(..)`.
fn without_restricted_visibility(line: &str) -> &str {
    if line.starts_with("pub(")
        && let Some(close) = line.find(')')
    {
        return line[close + 1..].trim_start();
    }
    line
}

/// Whether `text` starts with `word` as a whole word.
fn starts_with_word(text: &str, word: &str) -> bool {
    text.strip_prefix(word)
        .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
}

const fn is_ident(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}
