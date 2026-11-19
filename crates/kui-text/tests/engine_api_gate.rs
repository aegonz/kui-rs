//! kui-text's public API names no lock, apart from the old core's.
//!
//! The owned engine is lock-free by construction: no `Mutex`, `RwLock` or
//! `Arc<Mutex<..>>` crosses its API. This gate reads every `.rs` file under
//! `src/` and fails when a public item (a `pub` item, field, method or
//! re-export, or an `impl` header) mentions one, outside `pub mod internal`
//! and `#[cfg(test)]` modules. Comments are dropped first. It reads `pub`
//! items in private modules too, so it may over-report, never miss.
//!
//! The old core's shared-lock items are allowlisted by name. HC-2 deletes
//! the old core, and with it this allowlist; an entry that no longer
//! matches fails the gate, so the list only shrinks.

use std::fs;
use std::path::{Path, PathBuf};

/// The old core's public items that name its lock, as `file: item`. HC-2
/// deletes them and this list.
const LEGACY_ALLOWLIST: &[&str] = &[
    "counters.rs: lock_text_system",
    "measurer.rs: from_shared",
    "measurer.rs: shared",
];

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
            found.push((format!("{name}: {item}"), signature));
        }
    }
    let new: Vec<_> = found
        .iter()
        .filter(|(item, _)| !LEGACY_ALLOWLIST.contains(&item.as_str()))
        .map(|(item, signature)| format!("{item}: {signature}"))
        .collect();
    assert!(
        new.is_empty(),
        "{} public item(s) name a lock; the engine's API must not:\n{}",
        new.len(),
        new.join("\n")
    );
    let stale: Vec<_> = LEGACY_ALLOWLIST
        .iter()
        .filter(|entry| !found.iter().any(|(item, _)| item == *entry))
        .collect();
    assert!(
        stale.is_empty(),
        "allowlist entries that no longer name a lock; delete them: {stale:?}"
    );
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
    pub(crate) fn hidden(&self) -> Mutex<u8> {
        todo!()
    }
    fn private(&self) -> Mutex<u8> {
        todo!()
    }
}
pub type Alias = Arc<Mutex<u8>>;
pub use std::sync::RwLock;
impl From<Mutex<u8>> for Shared {}
// pub fn commented(&self) -> Mutex<u8>
/// pub fn documented(&self) -> Mutex<u8>
pub fn free() -> u8 { let lock = Mutex::new(0); 0 }
pub fn iter(&self) -> impl Iterator<Item = u8> + '_ { todo!() }
pub enum Message {
    Plain(u8),
    Locked(Arc<Mutex<u8>>),
}
pub mod internal {
    pub fn seam(system: &Mutex<u8>) {}
}
#[cfg(test)]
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
            "Alias",
            "use std::sync::RwLock",
            "impl From<Mutex<u8>> for Shared",
            "Message",
        ]
    );
}

/// `(item, signature)` for each public item in `source` whose signature
/// names a lock, in source order.
fn items_naming_a_lock(source: &str) -> Vec<(String, String)> {
    let code = public_code(source);
    let bytes = code.as_bytes();
    let mut starts: Vec<(usize, bool)> = code
        .match_indices("pub ")
        .filter(|(at, _)| *at == 0 || !is_ident(bytes[at - 1]))
        .map(|(at, _)| (at, false))
        .collect();
    // An `impl` header starts its line: one inside a signature
    // (`-> impl Iterator`) belongs to that signature.
    let mut line_start = 0;
    for line in code.split_inclusive('\n') {
        let indent = line.len() - line.trim_start().len();
        let rest = &line[indent..];
        if rest.starts_with("impl")
            && !rest[4..].starts_with(|c: char| c.is_alphanumeric() || c == '_')
        {
            starts.push((line_start + indent, true));
        }
        line_start += line.len();
    }
    starts.sort_unstable();
    starts
        .into_iter()
        .filter_map(|(at, is_impl)| {
            let signature = signature_at(&code[at..], is_impl);
            LOCKS
                .iter()
                .any(|lock| signature.contains(lock))
                .then(|| (item_name(&signature, is_impl), signature))
        })
        .collect()
}

/// `source` without comments, `pub mod internal` and `#[cfg(test)]`
/// modules. Top-level modules end at a line holding only `}`, as rustfmt
/// writes them.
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
        let module =
            line.starts_with("mod ") || (line.starts_with("pub") && line.contains(" mod "));
        if module && line.ends_with('{') && (cfg_test || line.starts_with("pub mod internal")) {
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

/// The signature starting at `code`: up to its body or `;`, or for a field
/// up to the `,` or `}` that ends it. A `pub enum` keeps its body: its
/// variants are public.
fn signature_at(code: &str, is_impl: bool) -> String {
    let code = code.replace("->", "  ").replace("=>", "  ");
    let is_enum = code.starts_with("pub enum ");
    let mut depth = 0i32;
    let mut braces = 0i32;
    let mut end = code.len();
    for (index, byte) in code.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'<' => depth += 1,
            b')' | b']' | b'>' => depth -= 1,
            b'{' if is_enum => braces += 1,
            b'}' if is_enum => {
                braces -= 1;
                if braces == 0 {
                    end = index;
                    break;
                }
            }
            b'{' | b';' if !is_enum => {
                end = index;
                break;
            }
            b',' | b'}' if depth <= 0 && !is_impl && !is_enum => {
                end = index;
                break;
            }
            _ => {}
        }
    }
    code[..end].split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The item's name: the identifier after its keywords, a field's name, or
/// the whole of a `use` or `impl`.
fn item_name(signature: &str, is_impl: bool) -> String {
    if is_impl || signature.starts_with("pub use ") {
        return signature.trim_start_matches("pub ").to_owned();
    }
    let keywords = [
        "pub", "fn", "struct", "enum", "type", "trait", "static", "const", "unsafe", "async",
        "extern", "mut",
    ];
    signature
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .find(|word| !word.is_empty() && !keywords.contains(word))
        .unwrap_or_default()
        .to_owned()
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
