//! URLs as the files they name: the one way from AppKit's URLs to
//! [`Files`], so that a file is the same value whichever way it came in.
//!
//! What asks for files does not always get them: an Apple Event or a
//! pasteboard can carry a web address, whose path looks like one on this
//! machine. Only a file URL of this machine becomes a [`FileRef`]; the rest
//! are counted as refused.

use std::ffi::{CStr, OsStr, c_char, c_int};
use std::os::unix::ffi::OsStrExt as _;
use std::ptr;

use kui_types::files::{FileRef, Files};
use objc2_06::msg_send;
use objc2_06::rc::Retained;
use objc2_foundation_03::{NSString, NSURL};

use crate::ns_string::utf8_of;

/// A path over this many bytes is refused: the system's `PATH_MAX`, which no
/// file call goes over. (It counts the NUL that ends a path, so the longest
/// path that opens has one byte less.)
pub(crate) const MAX_PATH_BYTES: usize = 1024;

/// Whether a folder is something that was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Folders {
    /// A panel that offers folders.
    Taken,
    /// Everywhere else. A document that is a folder on disk (`.rtfd`) counts
    /// as one: a panel for files offers it, and nothing could read it.
    Refused,
}

/// The files `urls` name, in order, and how many name none (`None`: an item
/// that had no URL).
///
/// A folder is known by the slash its URL ends in, as the system writes it.
/// The disk is not asked: this runs on the main thread, and a file may be on
/// a slow volume. A folder sent without the slash is for the read to refuse.
pub(crate) fn files_of(
    urls: impl IntoIterator<Item = Option<Retained<NSURL>>>,
    folders: Folders,
) -> Files {
    let mut files = Files::default();
    for url in urls {
        let file = url
            .filter(|url| folders == Folders::Taken || !url.hasDirectoryPath())
            .and_then(|url| file_of(&url));
        match file {
            Some(file) => files.files.push(file),
            None => files.refused = files.refused.saturating_add(1),
        }
    }
    files
}

/// The file `url` names, its path byte for byte as the file system calls
/// take it (a name's accented letters decomposed, as the URL also gives
/// them). `None` for any other URL, for a file URL of another machine, and
/// for one with no path, a path that cannot be represented or one over
/// [`MAX_PATH_BYTES`].
fn file_of(url: &NSURL) -> Option<FileRef> {
    if !url.isFileURL() || !of_this_machine(url) {
        return None;
    }
    // SAFETY: `fileSystemRepresentation`: no argument, a NUL-terminated C
    // string that lives as long as the URL and its autorelease pool, or
    // NULL when the path cannot be represented (which objc2's own binding,
    // a `NonNull`, does not allow for); copied before this returns.
    let path: *const c_char = unsafe { msg_send![url, fileSystemRepresentation] };
    if path.is_null() {
        return None;
    }
    // SAFETY: non-null, NUL-terminated, alive while `url` is.
    let bytes = unsafe { CStr::from_ptr(path) }.to_bytes();
    (bytes.starts_with(b"/") && bytes.len() <= MAX_PATH_BYTES)
        .then(|| FileRef::at(OsStr::from_bytes(bytes)))
}

/// Whether `url` names no machine, or this one: the path of a file URL with
/// another host leaves the host out, and would name a file here.
fn of_this_machine(url: &NSURL) -> bool {
    url.host().is_none_or(|host| {
        host.is_empty()
            || utf8_of(&host, |host| host.eq_ignore_ascii_case("localhost")) == Some(true)
    })
}

/// The URL of the file that the alias `record` names: what a script sends
/// with "as alias". `None` for a record that is not whole, for a path over
/// [`MAX_PATH_BYTES`], and for a file on a disk that is not mounted now.
///
/// Aliases are read here: the system's reader is not given data from other
/// programs. The answer is where the file was as the alias was made; one that
/// has moved since is not followed, and no disk is asked.
pub(crate) fn alias_url(record: &[u8]) -> Option<Retained<NSURL>> {
    let (path, folder) = path_in_alias(record, is_mounted)?;
    let path = NSString::from_str(&path);
    Some(NSURL::fileURLWithPath_isDirectory(&path, folder))
}

/// The path in an alias record, and whether it names a folder.
///
/// A record of version 2, all numbers big-endian: at 4 its size, at 6 its
/// version, at 8 whether it names a file or a folder, and from 150 on its
/// parts, each a tag, a length and that many bytes, up to an even number, the
/// last with the tag 0xFFFF. Part 19 is where the volume is mounted, and part
/// 18 the path from there, which starts with a slash unless the volume is `/`.
fn path_in_alias(record: &[u8], mounted: impl FnOnce(&str) -> bool) -> Option<(String, bool)> {
    let number = |at: usize| {
        let two = record.get(at..at + 2)?;
        Some(u16::from_be_bytes([two[0], two[1]]))
    };
    if usize::from(number(4)?) != record.len() || number(6)? != 2 {
        return None;
    }
    let (mut volume, mut path, mut at) = (None, None, 150);
    loop {
        let (tag, length) = (number(at)?, usize::from(number(at + 2)?));
        let part = record.get(at + 4..at + 4 + length)?;
        match tag {
            0xffff => break,
            18 => path = Some(part),
            19 => volume = Some(part),
            _ => {}
        }
        at += 4 + length + length % 2;
    }
    let (volume, path) = (volume?, path?);
    if volume.len() + path.len() > MAX_PATH_BYTES {
        return None;
    }
    let (volume, path) = (str::from_utf8(volume).ok()?, str::from_utf8(path).ok()?);
    if !volume.starts_with('/') || volume.contains('\0') || path.contains('\0') {
        return None;
    }
    let volume = volume.trim_end_matches('/');
    // The startup disk, whose name is now empty, is always there.
    if !volume.is_empty() && !mounted(volume) {
        return None;
    }
    let path = format!("{volume}/{}", path.trim_start_matches('/'));
    Some((path, number(8) == Some(1)))
}

/// Whether a disk is mounted at `place` now, by the system's own list.
///
/// The call is `getfsstat` with the flag `MNT_NOWAIT`: it gives what the
/// system knows already and asks no disk, so a disk or a server that does not
/// answer holds nobody up.
fn is_mounted(place: &str) -> bool {
    // SAFETY: with no buffer the call only counts the disks.
    let count = unsafe { libc::getfsstat(ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    // Room for some that are mounted between the two calls.
    let mut disks = Vec::<libc::statfs>::with_capacity(usize::try_from(count).unwrap_or(0) + 8);
    let room = disks.capacity() * size_of::<libc::statfs>();
    let Ok(room) = c_int::try_from(room) else {
        return false;
    };
    // SAFETY: the buffer has room for that many bytes.
    let filled = unsafe { libc::getfsstat(disks.as_mut_ptr(), room, libc::MNT_NOWAIT) };
    let filled = usize::try_from(filled).unwrap_or(0).min(disks.capacity());
    // SAFETY: the call filled this many, from the first on.
    unsafe { disks.set_len(filled) };
    disks.iter().any(|disk| {
        // SAFETY: the system ends the name with a NUL inside its array.
        let name = unsafe { CStr::from_ptr(disk.f_mntonname.as_ptr()) };
        name.to_bytes() == place.as_bytes()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Option<Retained<NSURL>> {
        let url = NSURL::URLWithString(&NSString::from_str(text));
        assert!(url.is_some(), "a URL at all: {text}");
        url
    }

    fn one(text: &str) -> Files {
        files_of([url(text)], Folders::Refused)
    }

    #[test]
    fn a_file_url_is_the_file_it_names() {
        for (text, path) in [
            ("file:///tmp/a.csv", "/tmp/a.csv"),
            ("file:///tmp/July%202026.csv", "/tmp/July 2026.csv"),
            ("file:///tmp/50%25%20off.csv", "/tmp/50% off.csv"),
            // One precomposed letter in, two characters out.
            ("file:///tmp/caf%C3%A9.csv", "/tmp/cafe\u{301}.csv"),
            // The Finder's "a/b.csv".
            ("file:///tmp/a:b.csv", "/tmp/a:b.csv"),
            ("file://localhost/tmp/a.csv", "/tmp/a.csv"),
            ("file://LocalHost/tmp/a.csv", "/tmp/a.csv"),
            // Whether it is there is for the read to say.
            ("file:///nowhere/gone.csv", "/nowhere/gone.csv"),
        ] {
            assert_eq!(one(text), Files::from_iter([FileRef::at(path)]), "{text}");
        }
    }

    /// Each has a path that would name a file on this machine, or none that
    /// can be represented.
    #[test]
    fn any_other_url_is_refused_and_never_a_local_file() {
        let refused = Files {
            files: Vec::new(),
            refused: 1,
        };
        for text in [
            "https://a.example/a.csv",
            "https://a.example/July%202026.csv",
            "http://localhost/a.csv",
            "https://a.example",
            "file://server/share/a.csv",
            "file://localhost",
            "a.csv",
            "mailto:a@a.example",
            // Bytes that are no text: the path cannot be represented.
            "file:///tmp/a%FFb.csv",
        ] {
            assert_eq!(one(text), refused, "{text}");
        }
        assert_eq!(files_of([None], Folders::Refused), refused, "no URL");
    }

    #[test]
    fn a_folder_is_a_file_only_where_folders_were_asked_for() {
        let folder = || [url("file:///tmp/Statements/")];
        assert_eq!(
            files_of(folder(), Folders::Taken),
            Files::from_iter([FileRef::at("/tmp/Statements")])
        );
        let refused = files_of(folder(), Folders::Refused);
        assert_eq!((refused.files.len(), refused.refused), (0, 1));
    }

    /// An alias record with these parts.
    fn alias(folder: bool, parts: &[(u16, &[u8])]) -> Vec<u8> {
        let mut record = vec![0; 150];
        record[7] = 2;
        record[9] = u8::from(folder);
        for (tag, part) in parts {
            let length = u16::try_from(part.len()).unwrap();
            record.extend(tag.to_be_bytes());
            record.extend(length.to_be_bytes());
            record.extend(*part);
            record.resize(record.len().next_multiple_of(2), 0);
        }
        record.extend([0xff, 0xff, 0, 0]);
        let size = u16::try_from(record.len()).unwrap();
        record[4..6].copy_from_slice(&size.to_be_bytes());
        record
    }

    /// The path in `record`, with every disk mounted.
    fn path_of(record: &[u8]) -> Option<(String, bool)> {
        path_in_alias(record, |_| true)
    }

    #[test]
    fn an_alias_names_the_file_it_was_made_of() {
        let odd = (2, &b"odd"[..]);
        let record = alias(false, &[odd, (18, b"tmp/July.csv"), (19, b"/")]);
        assert_eq!(path_of(&record), Some(("/tmp/July.csv".into(), false)));
        assert_eq!(
            files_of([alias_url(&record)], Folders::Refused),
            Files::from_iter([FileRef::at("/tmp/July.csv")])
        );
        let there = alias(true, &[(19, b"/Volumes/Disk"), (18, b"July")]);
        assert_eq!(path_of(&there), Some(("/Volumes/Disk/July".into(), true)));
        let folder = alias(true, &[(19, b"/"), (18, b"usr")]);
        assert_eq!(
            files_of([alias_url(&folder)], Folders::Taken).files.len(),
            1
        );
        assert_eq!(files_of([alias_url(&folder)], Folders::Refused).refused, 1);
    }

    /// The startup disk's file of the same name is another file. The parts
    /// are as macOS writes them for a file on a disk image.
    #[test]
    fn an_alias_of_a_file_on_another_disk_names_that_file() {
        for (path, whole) in [
            (&b"/top.csv"[..], "/Volumes/Disk/top.csv"),
            (b"/sub/July.csv", "/Volumes/Disk/sub/July.csv"),
        ] {
            let record = alias(false, &[(18, path), (19, b"/Volumes/Disk")]);
            assert_eq!(path_of(&record), Some((whole.into(), false)));
        }
    }

    /// Never the file of that path on the startup disk.
    #[test]
    fn an_alias_of_a_file_on_a_disk_that_is_gone_is_refused() {
        let record = alias(false, &[(18, b"/July.csv"), (19, b"/Volumes/Gone")]);
        let asked = |place: &str| {
            assert_eq!(place, "/Volumes/Gone");
            false
        };
        assert_eq!(path_in_alias(&record, asked), None);
        assert!(alias_url(&record).is_none(), "by the system's list");
        assert!(is_mounted("/") && !is_mounted("/Volumes") && !is_mounted(""));
        // Every Mac has a second one here.
        let device = alias(false, &[(18, b"/null"), (19, b"/dev")]);
        assert_eq!(
            files_of([alias_url(&device)], Folders::Refused),
            Files::from_iter([FileRef::at("/dev/null")])
        );
        let root = alias(false, &[(18, b"tmp/July.csv"), (19, b"/")]);
        assert!(path_in_alias(&root, |_| panic!("the startup disk is there")).is_some());
    }

    #[test]
    fn a_path_longer_than_the_system_takes_is_refused() {
        let name = "a".repeat(MAX_PATH_BYTES);
        let (fits, long) = (&name[1..], &name[..]);
        for (name, files, refused) in [(fits, 1, 0), (long, 0, 1)] {
            let url = one(&format!("file:///{name}"));
            assert_eq!((url.files.len(), url.refused), (files, refused));
            let record = alias(false, &[(18, name.as_bytes()), (19, b"/")]);
            assert_eq!(path_of(&record).is_some(), files == 1);
            let mut asked = false;
            let record = alias(false, &[(18, name.as_bytes()), (19, b"/Volumes/Disk")]);
            let _ = path_in_alias(&record, |_| {
                asked = true;
                true
            });
            assert!(!asked, "refused before anything is done with it");
        }
    }

    /// Whatever is wrong with it, it is refused or names some path.
    #[test]
    fn a_damaged_alias_is_refused_or_names_some_path() {
        let parts: [(u16, &[u8]); 2] = [(18, b"tmp/July.csv"), (19, b"/")];
        let good = alias(false, &parts);
        for length in 0..good.len() {
            let mut cut = good[..length].to_vec();
            assert_eq!(path_of(&cut), None, "{length} bytes");
            if length > 6 {
                // Cut, and says so.
                cut[4..6].copy_from_slice(&u16::try_from(length).unwrap().to_be_bytes());
                assert_eq!(path_of(&cut), None, "{length} bytes, and says so");
            }
        }
        for at in 0..good.len() {
            for byte in 0..=u8::MAX {
                let mut odd = good.clone();
                odd[at] = byte;
                let _ = path_of(&odd);
            }
        }
        let path = |parts: &[(u16, &[u8])]| path_of(&alias(false, parts));
        assert_eq!(path(&[(18, b"tmp/a")]), None, "no volume");
        assert_eq!(path(&[(19, b"/")]), None, "no path");
        assert_eq!(path(&[(18, b"tmp/a"), (19, b"")]), None, "not absolute");
        assert_eq!(path(&[(18, b"/tmp/a"), (19, b"")]), None, "nor its volume");
        let mut newer = good.clone();
        newer[7] = 3;
        assert_eq!(path_of(&newer), None, "another version");
        assert_eq!(path(&[(18, b"tmp/a\0b"), (19, b"/")]), None);
        assert_eq!(path(&[(18, b"tmp/\xff"), (19, b"/")]), None);
        // A size field unlike the real length is refused, even when every
        // part is otherwise in place and would on its own name a file.
        let mut lies = good.clone();
        let wrong = u16::try_from(good.len() + 2).unwrap();
        lies[4..6].copy_from_slice(&wrong.to_be_bytes());
        assert_eq!(path_of(&lies), None, "a size unlike the length");
    }

    #[test]
    fn what_is_refused_leaves_the_files_beside_it_in_order() {
        let mixed = files_of(
            [
                url("file:///tmp/a.csv"),
                None,
                url("https://a.example/x.csv"),
                url("file:///tmp/b.csv"),
            ],
            Folders::Taken,
        );
        assert_eq!(
            mixed,
            Files {
                files: ["/tmp/a.csv", "/tmp/b.csv"].map(FileRef::at).to_vec(),
                refused: 2,
            }
        );
        assert_eq!(files_of([], Folders::Taken), Files::default());
    }
}
