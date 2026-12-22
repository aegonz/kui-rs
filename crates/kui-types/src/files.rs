//! Files as values: what an app gets when a person picks, opens or saves
//! one.
//!
//! A [`FileRef`] is the right to one document: it has a name, and on a
//! desktop a path. The open panel and files opened from the Finder give the
//! same [`Files`], so an app has one place that takes them in.
//!
//! **A file from outside is not trusted,** and neither is its name: a file's
//! ending says what it calls itself, and not what is in it. No `Debug` here
//! prints a name or a path, so a log line that prints an event does not say
//! whose statement was opened.

use std::ffi::OsStr;
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// A kind of file, for a panel to offer, known by the endings of its files.
///
/// ```
/// use kui_types::files::FileType;
///
/// const OFX: FileType = FileType::new(&["ofx", "qfx"]);
/// assert_eq!(OFX.extensions(), ["ofx", "qfx"]);
/// ```
///
/// An ending is one part, without its dot. A wrong one stops the build:
///
/// ```compile_fail
/// use kui_types::files::FileType;
///
/// const OFX: FileType = FileType::new(&[".ofx", "qfx"]);
/// assert_eq!(OFX.extensions(), [".ofx", "qfx"]);
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileType {
    extensions: &'static [&'static str],
}

impl FileType {
    /// Comma-separated values.
    pub const CSV: Self = Self::new(&["csv"]);
    /// What cameras and screenshots make: JPEG, PNG and HEIC.
    pub const PICTURES: Self = Self::new(&["jpg", "jpeg", "png", "heic", "heif"]);

    /// Files that end in one of `extensions`: each one part, without its
    /// dot (`gz`, not `.gz` or `tar.gz`), the usual one first. Capitals do
    /// not matter: `ofx` also stands for `OFX`.
    ///
    /// Give it to a `const`, and a wrong ending stops the build.
    ///
    /// # Panics
    ///
    /// Outside a `const`: with no ending, or with one that is empty or
    /// holds a dot, a slash, a colon, a space or a control character.
    #[must_use]
    pub const fn new(extensions: &'static [&'static str]) -> Self {
        assert!(!extensions.is_empty(), "a file type has an ending");
        let mut left = extensions;
        while let [ending, rest @ ..] = left {
            assert!(
                is_one_part(ending.as_bytes()),
                "an ending is one part, without its dot: \"gz\", not \".gz\" or \"tar.gz\""
            );
            left = rest;
        }
        Self { extensions }
    }

    /// The endings of its files, the usual one first.
    #[must_use]
    pub const fn extensions(&self) -> &'static [&'static str] {
        self.extensions
    }
}

/// Whether `ending` can be a file name's last part after a dot.
const fn is_one_part(mut ending: &[u8]) -> bool {
    if ending.is_empty() {
        return false;
    }
    while let [byte, rest @ ..] = ending {
        if matches!(*byte, b'.' | b'/' | b':' | 0x7f | 0..=b' ') {
            return false;
        }
        ending = rest;
    }
    true
}

/// The right to one document, or to a folder where a panel picked one.
///
/// It is plain data and cheap to clone, and it may be sent to another
/// thread. Two are equal when they name the same path.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct FileRef(Arc<Document>);

#[derive(PartialEq, Eq, Hash)]
struct Document {
    path: PathBuf,
    /// The path's last part as text.
    name: Box<str>,
}

impl FileRef {
    /// The file at `path`.
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let last = path.components().next_back();
        let name = last
            .map_or(OsStr::new(""), Component::as_os_str)
            .to_string_lossy()
            .into();
        Self(Arc::new(Document { path, name }))
    }

    /// Its name with its ending, as the file system holds it: "July.csv". On
    /// a Mac an accent may be a character of its own there. Bytes that are
    /// no text show as U+FFFD.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0.name
    }

    /// Where it is, on a desktop. A platform that hands out documents
    /// without a place gives `None`.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        Some(&self.0.path)
    }
}

impl fmt::Debug for FileRef {
    /// Neither its name nor its path.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("FileRef(..)")
    }
}

/// Files that came in together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Files {
    /// The files, in the order they came.
    pub files: Vec<FileRef>,
    /// How many came with them that the app cannot have: things that are no
    /// files, folders where none were asked for (a document can be one on
    /// disk, such as `.rtfd`), and what is past the limit of one opening from
    /// the Finder. A panel's picks have no limit.
    pub refused: u32,
}

impl FromIterator<FileRef> for Files {
    /// These files, and none refused.
    fn from_iter<I: IntoIterator<Item = FileRef>>(files: I) -> Self {
        Self {
            files: files.into_iter().collect(),
            refused: 0,
        }
    }
}

/// What the open panel answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Opened {
    /// The person picked these.
    Files(Files),
    /// The person closed the panel without a choice.
    Cancelled,
}

/// What the save panel answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Saved {
    /// The person chose this place, and nothing is written yet: the app
    /// writes it. A file may be there already, which they agreed to replace.
    File(FileRef),
    /// The person closed the panel without a choice.
    Cancelled,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_has_a_name_and_a_path() {
        let file = FileRef::at("/Volumes/Ann/Statements/July 2026.csv");
        assert_eq!(file.name(), "July 2026.csv");
        assert_eq!(
            file.path(),
            Some(Path::new("/Volumes/Ann/Statements/July 2026.csv"))
        );
        assert_eq!(FileRef::at("/").name(), "/", "a name also without one");
        assert_eq!(FileRef::at("/a/..").name(), "..", "never the whole path");
        assert_eq!(FileRef::at("").name(), "");
        assert_eq!(FileRef::at("/a//b/"), FileRef::at("/a/b"), "one path");
        assert_eq!(FileRef::at("//"), FileRef::at("/"));
        assert_eq!(FileRef::at(PathBuf::from("/a/b")), FileRef::at("/a/b"));
        assert_ne!(FileRef::at("/a/b"), FileRef::at("/c/b"));
    }

    #[cfg(unix)]
    #[test]
    fn a_name_that_is_no_text_still_shows() {
        use std::os::unix::ffi::OsStrExt as _;
        let path = std::ffi::OsStr::from_bytes(b"/tmp/a\xffb.csv");
        assert_eq!(FileRef::at(path).name(), "a\u{fffd}b.csv");
        assert_eq!(FileRef::at(path).path(), Some(Path::new(path)), "as it is");
    }

    /// A line in a log that prints an answer or an event says neither what
    /// was opened nor where it was.
    #[test]
    fn debug_prints_no_name_and_no_path() {
        let file = FileRef::at("/Volumes/Ann/Statements/July.csv");
        let files = Files {
            files: vec![file.clone()],
            refused: 0,
        };
        for shown in [
            format!("{file:?} {file:#?}"),
            format!("{files:?} {files:#?}"),
            format!("{:?}", Opened::Files(files)),
            format!("{:?}", Saved::File(file)),
        ] {
            for part in ["Volumes", "Ann", "Statements", "July", "csv"] {
                assert!(!shown.contains(part), "{part} in {shown}");
            }
        }
    }

    /// Outside a `const` a wrong ending panics; the type's own example shows
    /// that inside one it stops the build.
    #[test]
    fn a_type_takes_only_endings_of_one_part() {
        let good: [&'static [&'static str]; 3] =
            [&["7z"], &["c++", "x-y", "a_b"], &["donn\u{e9}es", "c#"]];
        for good in good {
            assert_eq!(FileType::new(good).extensions(), good);
        }
        let bad: [&'static [&'static str]; 9] = [
            &[],
            &[""],
            &[" "],
            &[".csv"],
            &["tar.gz"],
            &["csv", "a/b"],
            &["a:b"],
            &["csv "],
            &["csv\0"],
        ];
        for endings in bad {
            let made = std::panic::catch_unwind(|| FileType::new(endings));
            assert!(made.is_err(), "{endings:?}");
        }
    }
}
