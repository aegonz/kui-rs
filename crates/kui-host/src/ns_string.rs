//! NSStrings to and from Rust text: an NSString's UTF-8, read with the
//! check objc2's conversions skip (F-754); text input's text, read lossy
//! from its UTF-16; and an NSString made unit for unit from UTF-16.
//!
//! objc2's unchecked reads cannot come back unnoticed (F-767): clippy
//! refuses `NSString::to_str` and `UTF8String` outside this module
//! (`disallowed-methods` in the workspace's clippy.toml), and the floor's
//! grep gate `ns-string` refuses `to_string` and formatting on an AppKit
//! or Foundation string getter in kui-host's source and examples.
//!
//! objc2's `to_str`, and the `Display` behind `to_string`, slice the
//! string's `UTF8String` by its UTF-8 length and never look at the
//! pointer. A string with no UTF-8 form (a lone UTF-16 surrogate, which an
//! input method, a keyboard layout, a posted key event or an Apple Event
//! can carry) has a NULL `UTF8String`, and the slice is then made from
//! NULL: a dev build aborts on it, a release build has undefined
//! behaviour. Its UTF-8 length (`lengthOfBytesUsingEncoding:`) is 0 then,
//! so [`utf8_of`] reads a length of 0 as no text and never converts it.
//!
//! Every NSString kui-host turns into Rust text goes through it, those it
//! made itself from Rust text too (a Metal buffer's label, a URL it parsed
//! from one: F-767 left the gates no exception to keep), but text input's,
//! which [`lossy_of`] reads: there a lone surrogate becomes U+FFFD, one
//! UTF-16 unit as it was, so the text keeps the input method's indices.
//!
//! winit converts the strings of the key events it gets itself, unchecked
//! (objc2 0.5's conversion, the same defect): kui-host's text view hands
//! it a key whose strings have no UTF-8 form as a copy with them read
//! lossy ([`has_no_utf8`], [`lossy_copy`]; `window::text_view`, F-769).
//! A key AppKit sends winit's view itself, while that view holds first
//! responder, and winit's other reads of AppKit strings (a dragged file's
//! path, its IME, which KUI keeps off) stay unchecked.

use std::ptr::NonNull;

use objc2_06::AnyThread;
use objc2_06::rc::{Retained, autoreleasepool};
use objc2_core_foundation_03::{CFIndex, CFRange, CFString};
use objc2_foundation_03::NSString;

/// The UTF-16 units [`lossy_of`] reads on the stack: a composition or a
/// committed string is a few characters; a longer one is read on the heap.
const STACK_UNITS: usize = 64;

// The release check's floor (F-767): a string of up to 64 units reads with
// no allocation; `lossy_of`'s tests read one of 64.
const _: () = assert!(STACK_UNITS >= 64, "a 64-unit string reads on the stack");

/// `read` run on `string`'s UTF-8, in an autorelease pool that ends before
/// this returns (a UTF-8 copy Foundation makes for the read ends with it).
/// `None`, with `read` not run, when the string's UTF-8 length is 0: an
/// empty string, or one with no UTF-8 form, whose `UTF8String` is NULL.
/// One lone surrogate anywhere makes the whole string's length 0, not that
/// of the part that converts: such a string reads as no text.
#[expect(
    clippy::disallowed_methods,
    reason = "the one use of objc2's unchecked read, once the UTF-8 length is not 0"
)]
pub(crate) fn utf8_of<R>(string: &NSString, read: impl FnOnce(&str) -> R) -> Option<R> {
    // The UTF-8 length itself, not `is_empty`, whose meaning objc2 may
    // change (its own note says a UTF-8 length of 0 is not always empty).
    let bytes = string.len();
    if bytes == 0 {
        return None;
    }
    Some(autoreleasepool(|pool| {
        // SAFETY: `UTF8String` is not NULL here, on two assumptions. Both
        // Foundation methods convert by the same strict rule, so a string
        // whose UTF-8 length is not 0 has a UTF-8 form (not so for an
        // NSString subclass that overrides one and not the other, or for a
        // UTF-8 copy Foundation fails to allocate; neither comes from
        // AppKit). And the string does not change between this length and
        // the two reads inside `to_str`: the caller holds it borrowed on
        // this thread for the call. The str does not outlive the pool:
        // `read` borrows it for the call only (its result cannot hold the
        // borrow).
        read(unsafe { string.to_str(pool) })
    }))
}

/// Whether `string` has no UTF-8 form: a UTF-8 length of 0 (one lone
/// surrogate anywhere makes it 0, [`utf8_of`]) with a UTF-16 length that is
/// not. The UTF-8 length is read first, so a string with text costs one
/// message send.
pub(crate) fn has_no_utf8(string: &NSString) -> bool {
    // The UTF-8 length itself, not `is_empty` ([`utf8_of`]).
    let bytes = string.len();
    bytes == 0 && string.length() > 0
}

/// `string` with each lone surrogate as U+FFFD ([`lossy_of`]), as a new
/// NSString, which has a UTF-8 form.
pub(crate) fn lossy_copy(string: &NSString) -> Retained<NSString> {
    lossy_of(string, NSString::from_str).0
}

/// `read` run on `string`'s text, decoded from its UTF-16 with each lone
/// surrogate as U+FFFD, and the string's length in UTF-16 units: the
/// text's own UTF-16 length is that length too (U+FFFD is one unit, as the
/// surrogate was), so ranges AppKit gives in the string's units hold in the
/// text.
///
/// The units go into a stack buffer of [`STACK_UNITS`] (the heap past
/// it), copied by CoreFoundation from the CFString the string is bridged
/// to (F-767): objc2 checks a message's types against its method's in a
/// debug build, and for `getCharacters:range:` that allocated; it does not
/// check a C call. The length stays a message, which costs no allocation
/// and, in a release build, up to a nanosecond less than CoreFoundation's
/// call on an Objective-C string. A string of one unit, a keystroke's most
/// common text, reads as its one character, with no buffer to clear and no
/// UTF-8 check after; in a longer one the ASCII start is narrowed to bytes
/// as it is, and only the rest decoded. No `UTF8String`, no autorelease
/// pool, and no allocation of its own for a string of up to
/// [`STACK_UNITS`] units; past them, the units and the text, the text
/// reserved at its UTF-8 length (at most one byte a unit over it, for a
/// surrogate pair).
pub(crate) fn lossy_of<R>(string: &NSString, read: impl FnOnce(&str) -> R) -> (R, usize) {
    let len = string.length();
    if len == 1 {
        let mut unit = [0];
        // SAFETY: `unit` is 1 long, the string's length just read.
        unsafe { copy_units(string, &mut unit) };
        // A lone surrogate is the one unit that is no character.
        let character = char::from_u32(u32::from(unit[0])).unwrap_or(char::REPLACEMENT_CHARACTER);
        return (read(character.encode_utf8(&mut [0; 4])), 1);
    }
    if len <= STACK_UNITS {
        let mut units = [0; STACK_UNITS];
        let units = &mut units[..len];
        // SAFETY: `units` is `len` long, the string's length just read.
        unsafe { copy_units(string, units) };
        // At most 3 bytes a unit: a unit alone is at most 3 bytes of UTF-8
        // (U+FFFD is 3), a pair 4.
        let mut bytes = [0; 3 * STACK_UNITS];
        // Text of a few units, a composition or a keystroke's few: text
        // that starts past ASCII is decoded whole; an ASCII start is
        // narrowed one unit at a time (the heap's 16-unit runs cost more
        // than they save here), and a rest decoded only if there is one.
        let mut end = 0;
        if units.first().is_some_and(|&unit| unit >= 0x80) {
            for character in chars_of(units) {
                end += character.encode_utf8(&mut bytes[end..]).len();
            }
        } else {
            for (byte, &unit) in bytes.iter_mut().zip(&*units) {
                if unit >= 0x80 {
                    break;
                }
                *byte = unit as u8;
                end += 1;
            }
            if end < len {
                for character in chars_of(&units[end..]) {
                    end += character.encode_utf8(&mut bytes[end..]).len();
                }
            }
        }
        let text = str::from_utf8(&bytes[..end]);
        debug_assert!(text.is_ok(), "whole characters are UTF-8");
        (read(text.unwrap_or_default()), len)
    } else {
        let mut units = vec![0; len];
        // SAFETY: as above.
        unsafe { copy_units(string, &mut units) };
        let ascii = ascii_prefix(&units);
        let rest = &units[ascii..];
        let mut bytes = Vec::with_capacity(ascii + utf8_bound(rest));
        bytes.extend(units[..ascii].iter().map(|&unit| unit as u8));
        let text = String::from_utf8(bytes);
        debug_assert!(text.is_ok(), "ASCII is UTF-8");
        let mut text = text.unwrap_or_default();
        text.extend(chars_of(rest));
        (read(&text), len)
    }
}

/// `string`'s first `units.len()` UTF-16 units into `units`.
///
/// # Safety
///
/// `units` is no longer than `string` at the call. Past its end,
/// CoreFoundation reads beyond the storage of a string of its own class
/// (it checks the range only in its own debug build), and makes Foundation
/// raise, through the Rust frames between, for a string it hands to
/// `getCharacters:range:` (a tagged pointer, an Objective-C subclass).
unsafe fn copy_units(string: &NSString, units: &mut [u16]) {
    let string: &CFString = string.as_ref();
    // A slice of `u16` is at most `isize::MAX` bytes long, so its length
    // fits a `CFIndex`.
    let range = CFRange::new(0, CFIndex::try_from(units.len()).unwrap_or(0));
    // SAFETY: `CFStringGetCharacters` writes the range's units into a live
    // buffer of as many (the range is the buffer's length, so it writes
    // nothing past it). The range lies inside the string by the caller's
    // promise: the caller reads the length just before, on this thread,
    // with nothing run between, and a string AppKit hands a text input
    // client is not changed by another thread during the call.
    unsafe { string.characters(range, units.as_mut_ptr()) };
}

/// How many of `units`' first units are ASCII (below 0x80): sixteen at a
/// time while they all are (a pass the compiler vectorizes), then one at a
/// time. For text past the stack buffer: 1 MB of ASCII reads in about a
/// quarter of the decode's time.
fn ascii_prefix(units: &[u16]) -> usize {
    const LANES: usize = 16;
    let mut at = 0;
    for lanes in units.chunks_exact(LANES) {
        if lanes.iter().fold(0, |any, &unit| any | unit) >= 0x80 {
            break;
        }
        at += LANES;
    }
    let rest = &units[at..];
    at + rest
        .iter()
        .position(|&unit| unit >= 0x80)
        .unwrap_or(rest.len())
}

/// The UTF-8 length of the text `units` decode to, or at most one byte a
/// unit over it: 1 a unit below 0x80, 2 below 0x800, 3 for any other
/// (one of a pair, whose character is 4 bytes, is 1 over; a lone
/// surrogate's U+FFFD is 3).
fn utf8_bound(units: &[u16]) -> usize {
    units
        .iter()
        .map(|&unit| match unit {
            0..0x80 => 1,
            0x80..0x800 => 2,
            _ => 3,
        })
        .sum()
}

/// The characters `units` decode to, each lone surrogate as U+FFFD.
fn chars_of(units: &[u16]) -> impl Iterator<Item = char> + '_ {
    char::decode_utf16(units.iter().copied())
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
}

/// `units` as an NSString, unit for unit, with no Rust string between: a
/// surrogate pair a range cuts keeps its half, where a Rust string would
/// turn it into U+FFFD, so the string keeps AppKit's indices (and a test
/// can make a string with no UTF-8 form).
pub(crate) fn of_units(units: &[u16]) -> Retained<NSString> {
    // SAFETY: NSString's initializer on a fresh allocation, which copies
    // `units.len()` UTF-16 units from a live slice (an empty slice's
    // pointer is dangling but aligned and non-null, and none is read).
    unsafe {
        NSString::initWithCharacters_length(
            NSString::alloc(),
            NonNull::from(units).cast(),
            units.len(),
        )
    }
}

/// What the tests that feed a string with no UTF-8 form to a site share:
/// a key-down carrying it, and the events a call logs.
#[cfg(test)]
pub(crate) mod testing {
    use std::fmt::Write as _;
    use std::sync::{Arc, Mutex, OnceLock};

    use objc2_06::rc::Retained;
    use objc2_06::runtime::AnyObject;
    use objc2_06::{ClassType, msg_send};
    use objc2_app_kit_03::{NSEvent, NSEventModifierFlags};
    use objc2_foundation_03::{NSPoint, NSString};

    /// A Command key-down whose two strings (its characters, and those with
    /// no modifiers but Shift) are `chars`.
    pub(crate) fn key_down(chars: &NSString) -> Retained<NSEvent> {
        // SAFETY: NSEvent's class factory, with its signature: a key-down's
        // type (10), a point, flags, a time, a window number, a nil
        // context, two strings, a `BOOL` and a key code in, an event out.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: 10usize,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: NSEventModifierFlags::Command,
                timestamp: 0.0f64,
                windowNumber: 0isize,
                context: std::ptr::null::<AnyObject>(),
                characters: chars,
                charactersIgnoringModifiers: chars,
                isARepeat: false,
                keyCode: 0u16
            ]
        };
        event.expect("a key event")
    }

    /// A held key's repeated key-down whose characters are `typed` and
    /// whose characters with no modifiers but Shift are `ignoring`, its
    /// other fields none of their defaults: a place, Command and left
    /// Shift (its device bit too), a time, a window number and a key code
    /// that are not 0.
    pub(crate) fn key_with(typed: &NSString, ignoring: &NSString) -> Retained<NSEvent> {
        // The device-dependent bit of the left Shift key (IOKit's
        // NX_DEVICELSHIFTKEYMASK), which winit reads to tell left from
        // right.
        let flags = NSEventModifierFlags(
            (NSEventModifierFlags::Command | NSEventModifierFlags::Shift).0 | 0x2,
        );
        // SAFETY: as [`key_down`]'s.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: 10usize,
                location: NSPoint::new(4.5, 6.0),
                modifierFlags: flags,
                timestamp: 7.25f64,
                windowNumber: 3isize,
                context: std::ptr::null::<AnyObject>(),
                characters: typed,
                charactersIgnoringModifiers: ignoring,
                isARepeat: true,
                keyCode: 38u16
            ]
        };
        event.expect("a key event")
    }

    /// Asserts that `string`, as read back from the AppKit or Foundation
    /// object a test put it in, is one lone surrogate still: one UTF-16
    /// unit and no UTF-8 length. A test that logs it empty would pass with
    /// the check gone if the object had dropped it to empty instead.
    pub(crate) fn assert_lone(string: Option<&NSString>, what: &str) {
        let string = string.unwrap_or_else(|| panic!("{what}: no string"));
        assert_eq!(
            (string.length(), string.len()),
            (1, 0),
            "{what}: a lone surrogate still"
        );
    }

    /// The events at `level` and above `run` raised on this thread, each
    /// as its fields, ` name=value` apiece. No line is missed for another
    /// thread having reached it first ([`hold_interest`]).
    pub(crate) fn logged(level: tracing::Level, run: impl FnOnce()) -> Vec<String> {
        hold_interest();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let keep = Keep {
            level,
            lines: Arc::clone(&lines),
        };
        tracing::subscriber::with_default(keep, run);
        std::mem::take(&mut *lines.lock().expect("no panic held it"))
    }

    /// Make a capture see each line its thread reaches, whichever thread
    /// reached the line first (F-866). A test that reaches a line a
    /// capturing test also reaches must call this first: [`logged`] does,
    /// and so do the app event tests' route and the host seam tests'
    /// executor.
    ///
    /// tracing works out once, when a thread first reaches a log line,
    /// whether any subscriber wants it, and keeps the answer. While at most
    /// one subscriber is registered (a lone capture), it asks only the
    /// reaching thread's own subscriber, and takes no lock. So a line
    /// another test reaches first, with nothing capturing on its thread,
    /// can be kept as "never" after a capture here worked every line out
    /// afresh, and the capture misses it.
    ///
    /// Two subscribers that take nothing are registered for good, so the
    /// count of registered subscribers never falls to one. tracing then
    /// asks every registered subscriber, under the lock it registers a
    /// subscriber under: a capture already registered is asked, and one
    /// registered later works every line out again after. What is left is
    /// a test that does not call this, first reaching a shared line before
    /// any test has, and stalled through another test's whole capture set
    /// up: far rarer, and none of the tests that share app event lines.
    pub(crate) fn hold_interest() {
        static HELD: OnceLock<[tracing::Dispatch; 2]> = OnceLock::new();
        HELD.get_or_init(|| [tracing::Dispatch::new(Deaf), tracing::Dispatch::new(Deaf)]);
    }

    /// A subscriber that takes nothing ([`hold_interest`]).
    struct Deaf;

    impl tracing::Subscriber for Deaf {
        fn register_callsite(
            &self,
            _: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            tracing::subscriber::Interest::never()
        }

        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::OFF)
        }

        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            false
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, _: &tracing::Event<'_>) {}

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// Whether the line `line` holds the field `name` empty.
    pub(crate) fn empty(line: &str, name: &str) -> bool {
        let field = format!("{name}=");
        line.split(' ').any(|word| word == field)
    }

    /// A subscriber that keeps each event's fields, for [`logged`].
    struct Keep {
        level: tracing::Level,
        lines: Arc<Mutex<Vec<String>>>,
    }

    impl tracing::Subscriber for Keep {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= self.level
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = String::new();
            event.record(&mut Fields(&mut line));
            self.lines.lock().expect("no panic held it").push(line);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// An event's fields, written ` name=value` apiece.
    struct Fields<'a>(&'a mut String);

    impl tracing::field::Visit for Fields<'_> {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            let _ = write!(self.0, " {}={value}", field.name());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }
}

#[cfg(test)]
mod tests {
    use objc2_foundation_03::{NSMutableString, NSString};

    use super::{STACK_UNITS, lossy_of, of_units as units, utf8_of};

    /// A line another thread reaches first, with nothing capturing there,
    /// while this thread's capture is the only subscriber, is still
    /// captured here (F-866): its interest is not kept from the other
    /// thread's answer alone. Run alone, a capture with no held interest
    /// misses it.
    #[test]
    fn a_line_another_thread_reaches_first_is_still_captured() {
        fn line(n: u32) {
            tracing::warn!(n, "reached on two threads");
        }
        let lines = super::testing::logged(tracing::Level::WARN, || {
            std::thread::spawn(|| line(1))
                .join()
                .expect("the thread ran");
            line(2);
        });
        assert_eq!(lines, [" message=reached on two threads n=2"]);
    }

    /// `units` read lossy: its text, the text's UTF-16 length and the
    /// string's own.
    fn lossy(units: &[u16]) -> (String, usize, usize) {
        let (text, len) = lossy_of(&super::of_units(units), str::to_owned);
        let text_units = text.encode_utf16().count();
        (text, text_units, len)
    }

    /// Text input's read puts U+FFFD for each lone surrogate, high or low,
    /// alone or among text, and keeps the rest: the text's UTF-16 length is
    /// the string's. A valid pair stays one character; an empty string is
    /// empty.
    #[test]
    fn a_lone_surrogate_reads_lossy_as_one_unit() {
        let cases: [(&[u16], &str); 8] = [
            (&[0xD800], "\u{FFFD}"),
            (&[0xDC00], "\u{FFFD}"),
            (&[0x61, 0xD800, 0x62], "a\u{FFFD}b"),
            (&[0xD800, 0x61], "\u{FFFD}a"),
            (&[0xDC00, 0xD800], "\u{FFFD}\u{FFFD}"),
            (&[0x61, 0xD83D, 0xDE00], "a\u{1F600}"),
            (&[0x61, 0xF1, 0x62], "añb"),
            (&[], ""),
        ];
        for (units, expected) in cases {
            assert_eq!(
                lossy(units),
                (expected.to_owned(), units.len(), units.len()),
                "lossy read of {units:x?}"
            );
        }
        let (pair, _, _) = lossy(&[0xD83D, 0xDE00]);
        assert_eq!(pair.chars().count(), 1, "a valid pair is one character");
    }

    /// Strings just under, at and past the stack buffer's length (read on
    /// the heap) read as std's lossy decode of the same units, each ending
    /// in a pair and a lone surrogate; two at its length whose text fills
    /// the byte buffer (3 bytes a unit: U+6C34, and lone surrogates read
    /// as U+FFFD); a mutable string too.
    #[test]
    fn a_string_past_the_stack_buffer_reads_lossy_too() {
        for len in [
            STACK_UNITS - 1,
            STACK_UNITS,
            STACK_UNITS + 1,
            4 * STACK_UNITS + 3,
        ] {
            let mut units: Vec<u16> = "é水".encode_utf16().cycle().take(len - 3).collect();
            units.extend([0xD83D, 0xDE00, 0xDC00]);
            let expected = String::from_utf16_lossy(&units);
            assert_eq!(lossy(&units), (expected, len, len), "{len} units");
        }
        for unit in [0x6C34, 0xD800] {
            let units = [unit; STACK_UNITS];
            let expected = String::from_utf16_lossy(&units);
            assert_eq!(expected.len(), 3 * STACK_UNITS);
            assert_eq!(
                lossy(&units),
                (expected, STACK_UNITS, STACK_UNITS),
                "{unit:x}"
            );
        }
        let mutable = NSMutableString::from_str("a mutable string, é");
        assert_eq!(
            lossy_of(&mutable, str::to_owned),
            ("a mutable string, é".to_owned(), 19)
        );
    }

    /// Text with an ASCII start, which the read narrows as it is, then
    /// anything (U+0080, the first unit past ASCII, a two-byte and a
    /// three-byte character, a pair, a lone surrogate, 40 units of ASCII
    /// again) reads as std's lossy decode of the same units, on the stack
    /// and on the heap, the start ending inside and at each edge of the
    /// 16-unit runs the heap's ASCII scan takes, with whole runs of ASCII
    /// after the rest; and a rest of two-byte characters only (no pair whose
    /// one byte over could make up for a two-byte character counted short).
    /// On the heap it allocates twice, the units and the text, the text
    /// reserved whole (no third allocation to grow it).
    #[test]
    fn an_ascii_start_reads_as_it_is_and_the_rest_decoded() {
        let tail: Vec<u16> = "\u{80}é水\u{1F600}z"
            .encode_utf16()
            .chain([0xDC00])
            .chain([0x7A; 40])
            .collect();
        let two_bytes: Vec<u16> = "éñ".encode_utf16().cycle().take(20).collect();
        for ascii in [0, 1, 15, 16, 17, 31, 32, 33, 59, 64, 70, 200] {
            for rest in [&[][..], &tail, &two_bytes] {
                let mut units: Vec<u16> = (0..ascii)
                    .map(|at| u16::from(b'a' + (at % 26) as u8))
                    .collect();
                units.extend(rest);
                let expected = String::from_utf16_lossy(&units);
                let string = super::of_units(&units);
                let before = crate::alloc_counter::thread_snapshot();
                let read = lossy_of(&string, str::len);
                let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
                let what = format!("{ascii} ASCII units, then {} more", rest.len());
                assert_eq!(read, (expected.len(), units.len()), "{what}");
                assert_eq!(
                    lossy(&units),
                    (expected, units.len(), units.len()),
                    "{what}"
                );
                let heap = if units.len() > STACK_UNITS { 2 } else { 0 };
                assert_eq!(delta.allocs, heap, "{what}: {delta:?}");
            }
        }
    }

    /// A string of one unit reads as its character, with no allocation: at
    /// each edge of UTF-8's one-, two- and three-byte forms, each edge of
    /// the surrogates (U+FFFD for each), NUL, and a mutable string's (not a
    /// tagged pointer). Two units do not take the one unit's read.
    #[test]
    fn a_string_of_one_unit_reads_as_its_character() {
        for unit in [
            0, 0x61, 0x7F, 0x80, 0xE9, 0x7FF, 0x800, 0x6C34, 0xD7FF, 0xD800, 0xDBFF, 0xDC00,
            0xDFFF, 0xE000, 0xFFFD, 0xFFFF,
        ] {
            let expected = String::from_utf16_lossy(&[unit]);
            let string = units(&[unit]);
            let before = crate::alloc_counter::thread_snapshot();
            let read = lossy_of(&string, |text| text == expected);
            let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
            assert_eq!(read, (true, 1), "{unit:x}");
            assert!(delta.is_zero(), "{unit:x}: {delta:?}");
        }
        let mutable = NSMutableString::from_str("é");
        assert_eq!(lossy_of(&mutable, str::to_owned), ("é".to_owned(), 1));
        assert_eq!(lossy(&[0xE9, 0x61]), ("éa".to_owned(), 2, 2));
    }

    /// A string of up to 64 units reads with no allocation, in a debug
    /// build too (the units copied by CoreFoundation's C call, which objc2
    /// does not check against a method's types; F-767): one ASCII
    /// character, 40, 64 CJK units (the byte buffer's whole 192), 63 then a
    /// lone surrogate. One of 65 is read on the heap: the control, so the
    /// count sees one.
    #[test]
    fn a_string_of_up_to_64_units_reads_with_no_allocation() {
        let mut lone: Vec<u16> = "é".encode_utf16().cycle().take(63).collect();
        lone.push(0xD800);
        for (what, string, len) in [
            ("1 ASCII", NSString::from_str("a"), 1),
            ("40 ASCII", NSString::from_str(&"a".repeat(40)), 40),
            ("64 CJK", NSString::from_str(&"水".repeat(64)), 64),
            ("63 and a lone surrogate", units(&lone), 64),
        ] {
            let before = crate::alloc_counter::thread_snapshot();
            let read = lossy_of(&string, str::len);
            let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
            assert!(delta.is_zero(), "{what}: {delta:?}");
            assert_eq!(read.1, len, "{what}");
        }
        let past = NSString::from_str(&"a".repeat(STACK_UNITS + 1));
        let before = crate::alloc_counter::thread_snapshot();
        let read = lossy_of(&past, str::len);
        let delta = crate::alloc_counter::thread_snapshot().delta_since(before);
        assert_eq!(read, (65, 65));
        assert!(!delta.is_zero(), "65 units are read on the heap");
    }

    /// A string with a lone surrogate, alone or among text that converts,
    /// high or low, has UTF-8 length 0 and reads as none, `read` not run:
    /// the case whose `UTF8String` is NULL.
    #[test]
    fn a_string_with_no_utf8_form_reads_as_none() {
        for lone in [
            &[0xD800][..],
            &[0xDC00],
            &[0x61, 0xD800, 0x62],
            &[0xD800, 0x61],
            &[0x61, 0xDC00],
            &[0xDC00, 0xD800],
        ] {
            let string = units(lone);
            assert_eq!(string.length(), lone.len(), "{lone:x?}: its UTF-16 units");
            assert_eq!(string.len(), 0, "{lone:x?}: no UTF-8 length");
            assert_eq!(
                utf8_of(&string, |_| unreachable!("read for {lone:x?}")),
                None::<()>
            );
        }
    }

    /// An empty string reads as none; text that converts reads whole, a
    /// surrogate pair as its one character, a mutable string's too (which
    /// Foundation copies into the pool for the read).
    #[test]
    fn text_reads_whole_and_empty_reads_as_none() {
        assert_eq!(utf8_of(&NSString::new(), str::to_owned), None);
        assert_eq!(
            utf8_of(&NSString::from_str("añb"), str::to_owned).as_deref(),
            Some("añb")
        );
        assert_eq!(
            utf8_of(&units(&[0x61, 0xD83D, 0xDE00]), str::to_owned).as_deref(),
            Some("a\u{1F600}")
        );
        let mutable = NSMutableString::from_str("a composition longer than 23 bytes, é");
        assert_eq!(
            utf8_of(&mutable, str::len),
            Some("a composition longer than 23 bytes, é".len())
        );
    }
}
