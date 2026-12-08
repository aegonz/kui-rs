//! Text prop and inline-formatted value types: [`Text`] and [`InlineText`].
//!
//! Widget props hold only cheap-to-compare values: a [`Text`] is either a
//! `'static` string slice or a pointer-compared [`ByPtr<Arc<str>>`]. It
//! intentionally does not implement `From<String>` so a `view` cannot allocate
//! a fresh string on every Build; changing values are read at the leaf through
//! [`Label::of`](crate::Label::of) or [`Label::memo`](crate::Label::memo).
//!
//! [`InlineText`] stores up to `N` UTF-8 bytes inline (`Copy + PartialEq`,
//! zero heap allocations), so a [`kui_core::phase::Memo`] that formats a
//! ticking value into `InlineText` compares by bytes and backdates whenever
//! ticks stay below the displayed precision.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use kui_core::cells::ByPtr;

/// Text carried in widget props: either a `'static` slice or a shared
/// `Arc<str>` compared by pointer ([`ByPtr`]).
///
/// - [`Self::Static`] compares by value (with a fast pointer-equality check
///   first) and allocates nothing.
/// - [`Self::Shared`] compares by pointer in `O(1)` (`Arc::ptr_eq`); two
///   handles sharing one allocation are equal, while two distinct allocations
///   with identical bytes are not.
/// - [`Self::share`] (and [`Clone`], which delegates to it) copies a static
///   reference or bumps the `Arc` refcount with zero heap allocations.
///
/// ```
/// use std::sync::Arc;
/// use kui_core::cells::ByPtr;
/// use kui_widgets::Text;
///
/// let title: Text = "Activity Log".into();
/// assert_eq!(title.as_str(), "Activity Log");
/// assert_eq!(title, Text::from("Activity Log"));
///
/// let shared = ByPtr::new(Arc::<str>::from("draft"));
/// let a = Text::from(shared.share());
/// let b = a.share();
/// assert_eq!(a, b);
/// assert_ne!(a, Text::from("draft"));
/// ```
#[derive(Debug)]
pub enum Text {
    /// A compile-time string slice (zero allocation, compared by value).
    Static(&'static str),
    /// A runtime string shared by pointer ([`ByPtr`], compared in `O(1)`).
    Shared(ByPtr<Arc<str>>),
}

impl Text {
    /// The empty static text (`""`).
    pub const EMPTY: Self = Self::Static("");

    /// Wrap a pre-allocated runtime `Arc<str>` for pointer-compared sharing in
    /// props.
    ///
    /// Takes `Arc<str>` directly (never `String` or `&str`) so a `view` cannot
    /// accidentally allocate a fresh `Arc` on every Build: create the shared
    /// `Arc<str>` once in state and clone/share its handle into props.
    #[must_use]
    pub const fn shared(text: Arc<str>) -> Self {
        Self::Shared(ByPtr::new(text))
    }

    /// Borrow the text as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Static(s) => s,
            Self::Shared(shared) => shared,
        }
    }

    /// Length in UTF-8 bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_str().len()
    }

    /// Whether the text has zero bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_str().is_empty()
    }

    /// Cheaply share this handle with zero heap allocations: copies the static
    /// slice pointer or bumps the [`ByPtr`] refcount.
    #[must_use]
    pub fn share(&self) -> Self {
        match self {
            Self::Static(s) => Self::Static(s),
            Self::Shared(shared) => Self::Shared(shared.share()),
        }
    }
}

impl Default for Text {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl Clone for Text {
    fn clone(&self) -> Self {
        self.share()
    }
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => std::ptr::eq(*a, *b) || a == b,
            (Self::Shared(a), Self::Shared(b)) => a == b,
            _ => false,
        }
    }
}

impl Eq for Text {}

impl Hash for Text {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match self {
            Self::Static(s) => {
                0_u8.hash(state);
                s.hash(state);
            }
            Self::Shared(shared) => {
                1_u8.hash(state);
                shared.hash(state);
            }
        }
    }
}

impl Deref for Text {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&'static str> for Text {
    fn from(s: &'static str) -> Self {
        Self::Static(s)
    }
}

impl From<ByPtr<Arc<str>>> for Text {
    fn from(shared: ByPtr<Arc<str>>) -> Self {
        Self::Shared(shared)
    }
}

/// Error returned when a write exceeds an [`InlineText`]'s fixed capacity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InlineTextFull;

impl fmt::Display for InlineTextFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("inline text buffer capacity exceeded")
    }
}

impl std::error::Error for InlineTextFull {}

/// Fixed-capacity UTF-8 string stored inline (`Copy + PartialEq`, zero heap
/// allocations), intended for derived text inside [`kui_core::phase::Memo`].
///
/// Only the active prefix (`..len`) participates in equality, ordering,
/// hashing, and formatting.
///
/// ```
/// use kui_widgets::InlineText;
///
/// let a: InlineText<16> = InlineText::format_truncating(format_args!("{:.2}", 100.121));
/// let b: InlineText<16> = InlineText::format_truncating(format_args!("{:.2}", 100.124));
/// assert_eq!(a, b);
/// assert_eq!(a.as_str(), "100.12");
/// ```
#[derive(Clone, Copy)]
pub struct InlineText<const N: usize = 64> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> InlineText<N> {
    /// An empty inline buffer of capacity `N` bytes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            buf: [0; N],
            len: 0,
        }
    }

    /// Construct from `s` if it fits in `N` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`InlineTextFull`] when `s.len() > N`.
    pub fn try_from_str(s: &str) -> Result<Self, InlineTextFull> {
        let mut out = Self::new();
        out.try_push_str(s)?;
        Ok(out)
    }

    /// Construct from `s`, truncating cleanly at the last UTF-8 character
    /// boundary at or below `N` bytes.
    #[must_use]
    pub fn from_str_truncating(s: &str) -> Self {
        let mut out = Self::new();
        let _ = out.push_str_truncating(s);
        out
    }

    /// Format `args` into a fresh inline buffer, failing if the formatted
    /// output exceeds `N` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`InlineTextFull`] when the formatted output does not fit (or
    /// when a `Display` implementation returns an error).
    pub fn try_format(args: fmt::Arguments<'_>) -> Result<Self, InlineTextFull> {
        let mut out = Self::new();
        fmt::Write::write_fmt(&mut out, args).map_err(|_| InlineTextFull)?;
        Ok(out)
    }

    /// Format `args` into a fresh inline buffer, truncating cleanly on a UTF-8
    /// character boundary if output exceeds `N` bytes. Once truncated, later
    /// chunks in `args` are discarded so no trailing characters appear after a
    /// dropped scalar.
    #[must_use]
    pub fn format_truncating(args: fmt::Arguments<'_>) -> Self {
        struct Truncating<'a, const M: usize> {
            out: &'a mut InlineText<M>,
            truncated: bool,
        }

        impl<const M: usize> fmt::Write for Truncating<'_, M> {
            fn write_str(&mut self, s: &str) -> fmt::Result {
                if !self.truncated && self.out.push_str_truncating(s) {
                    self.truncated = true;
                }
                Ok(())
            }
        }

        let mut out = Self::new();
        let mut writer = Truncating {
            out: &mut out,
            truncated: false,
        };
        let _ = fmt::Write::write_fmt(&mut writer, args);
        out
    }

    /// Append `s` if it fits in the remaining capacity; leaves `self` unchanged
    /// on overflow.
    ///
    /// # Errors
    ///
    /// Returns [`InlineTextFull`] when `s.len() > self.remaining()`.
    pub fn try_push_str(&mut self, s: &str) -> Result<(), InlineTextFull> {
        if s.len() > self.remaining() {
            return Err(InlineTextFull);
        }
        let end = self.len + s.len();
        self.buf[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }

    /// Append as many complete UTF-8 characters from `s` as fit in the
    /// remaining capacity. Returns `true` if `s` was truncated.
    pub fn push_str_truncating(&mut self, s: &str) -> bool {
        let avail = self.remaining();
        let take = if s.len() <= avail {
            s.len()
        } else {
            s.floor_char_boundary(avail)
        };
        let end = self.len + take;
        self.buf[self.len..end].copy_from_slice(&s.as_bytes()[..take]);
        self.len = end;
        take < s.len()
    }

    /// Borrow the active UTF-8 string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes()).expect("InlineText always holds valid UTF-8")
    }

    /// Borrow the active UTF-8 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }

    /// Active byte length.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the buffer is empty.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Total capacity `N` in bytes.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Remaining free bytes (`N - len`).
    #[must_use]
    pub const fn remaining(&self) -> usize {
        N - self.len
    }

    /// Reset the active length to zero without clearing the backing array.
    pub const fn clear(&mut self) {
        self.len = 0;
    }
}

impl<const N: usize> Default for InlineText<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> PartialEq for InlineText<N> {
    fn eq(&self, other: &Self) -> bool {
        self.as_bytes() == other.as_bytes()
    }
}

impl<const N: usize> Eq for InlineText<N> {}

impl<const N: usize> PartialOrd for InlineText<N> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for InlineText<N> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl<const N: usize> Hash for InlineText<N> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

impl<const N: usize> Deref for InlineText<N> {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> AsRef<str> for InlineText<N> {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl<const N: usize> fmt::Debug for InlineText<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl<const N: usize> fmt::Display for InlineText<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Appends formatted chunks via [`InlineText::try_push_str`].
///
/// Overflow fails **per chunk**: a multi-chunk `write!(buf, "{a}{b}")` that
/// overflows in `b` returns `Err(fmt::Error)` and leaves `a` written in `buf`.
/// Use [`InlineText::try_format`] when atomic all-or-nothing formatting into a
/// fresh buffer is needed.
impl<const N: usize> fmt::Write for InlineText<N> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.try_push_str(s).map_err(|_| fmt::Error)
    }
}
