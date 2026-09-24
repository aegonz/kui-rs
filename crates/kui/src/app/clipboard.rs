//! System clipboard interface.
//!
//! [`ClipboardService`] is a trait so apps and tests can swap the underlying
//! implementation. The framework ships two backends:
//!
//! - [`MemoryClipboardService`] — thread-safe, in-memory, no system
//!   dependencies. This is the **deliberate container default** so tests and
//!   headless renders stay isolated from the developer's real clipboard.
//! - [`SystemClipboardService`] — OS-backed via `arboard` (always compiled,
//!   no feature flag). Apps install it explicitly via `App::with_clipboard`;
//!   the container default is intentionally left as `MemoryClipboardService`.
//!
//! The trait is exposed through [`crate::component::ComponentServices`] so
//! components reach the clipboard via `cx.services().clipboard()` instead of
//! threading a parameter through every layer.
//!
//! # Why a trait, not a concrete `Arboard` wrapper
//!
//! - Tests need an isolated clipboard so they don't stomp on the developer's
//!   real one. A trait with a memory backend gives that for free.
//! - Headless or server-side renders (golden-image harness, snapshot tools)
//!   don't have a system clipboard at all.
//! - Some platforms (Wayland under certain configurations, restricted iframes
//!   for the future webview backend) expose async-only clipboards. The
//!   abstraction keeps those swap-in paths open.
//!
//! # API shape — synchronous
//!
//! Reading and writing the system clipboard is a millisecond-scale syscall,
//! not a multi-second I/O operation. A synchronous `Result` API matches the
//! reality of every desktop platform we target and avoids forcing every
//! component that uses clipboard data to be `async`. Tasks that genuinely
//! need to run off-thread can wrap the call themselves.

use std::sync::{Arc, Mutex};

/// Failure modes when reading or writing the clipboard.
#[derive(Debug, Clone)]
pub enum ClipboardError {
    /// The clipboard is currently empty (read paths).
    Empty,
    /// The clipboard contains a value of an incompatible type for the
    /// requested format (e.g. trying to read text when only an image is
    /// present).
    WrongType,
    /// The platform clipboard is unavailable (e.g. headless harness with no
    /// service installed, or system-level lockout).
    Unavailable,
    /// Backend-specific error message — used by real system implementations.
    Backend(String),
}

impl std::fmt::Display for ClipboardError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty => write!(f, "clipboard is empty"),
            Self::WrongType => write!(f, "clipboard contains a different type"),
            Self::Unavailable => write!(f, "clipboard is unavailable"),
            Self::Backend(msg) => write!(f, "clipboard backend error: {msg}"),
        }
    }
}

impl std::error::Error for ClipboardError {}

/// Result type returned by clipboard operations.
pub type ClipboardResult<T> = Result<T, ClipboardError>;

/// Backend-agnostic clipboard interface.
///
/// All methods take `&self` so a shared `Arc<dyn ClipboardService>` can flow
/// through `ComponentServices` without locking discipline at the trait level.
/// Implementations handle their own internal synchronisation.
pub trait ClipboardService: Send + Sync {
    /// Read the current text payload, or [`ClipboardError::Empty`] if none.
    ///
    /// Note on `WrongType`: the system backend (`SystemClipboardService`)
    /// maps arboard's `ContentNotAvailable` to `Empty` and cannot distinguish
    /// it from a genuinely empty clipboard, so it returns `Empty` for both;
    /// `WrongType` from the system backend arises only when content exists but
    /// fails format conversion (arboard `ConversionFailure`). Type-tracking
    /// backends like `MemoryClipboardService` report `WrongType` for any
    /// payload-type mismatch (e.g. reading text when an image is stored).
    fn read_text(&self) -> ClipboardResult<String>;

    /// Write `text` as the new clipboard payload. Replaces any existing
    /// content (text or image).
    fn write_text(&self, text: &str) -> ClipboardResult<()>;

    /// Read the current image as raw RGBA8 bytes plus dimensions, or
    /// [`ClipboardError::Empty`] / [`ClipboardError::WrongType`].
    ///
    /// Default implementation returns [`ClipboardError::Unavailable`] so a
    /// backend that only handles text doesn't have to provide a stub.
    ///
    /// Note on `WrongType`: the system backend (`SystemClipboardService`)
    /// maps arboard's `ContentNotAvailable` to `Empty` and cannot distinguish
    /// it from a genuinely empty clipboard, so it returns `Empty` for both;
    /// `WrongType` from the system backend arises only when content exists but
    /// fails format conversion (arboard `ConversionFailure`). Type-tracking
    /// backends like `MemoryClipboardService` report `WrongType` for any
    /// payload-type mismatch (e.g. reading image data when text is stored).
    fn read_image(&self) -> ClipboardResult<ClipboardImage> {
        Err(ClipboardError::Unavailable)
    }

    /// Write `image` to the clipboard. Default: unavailable.
    fn write_image(&self, _image: &ClipboardImage) -> ClipboardResult<()> {
        Err(ClipboardError::Unavailable)
    }

    /// Clear all clipboard contents.
    fn clear(&self) -> ClipboardResult<()>;
}

/// Raw RGBA8 image used by [`ClipboardService::read_image`] /
/// [`ClipboardService::write_image`]. Width × height × 4 bytes per pixel.
#[derive(Debug, Clone)]
pub struct ClipboardImage {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Raw RGBA8 pixel data, length must equal `width * height * 4`.
    pub bytes: Arc<[u8]>,
}

// ---------------------------------------------------------------------------
// In-memory implementation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
enum MemoryEntry {
    #[default]
    Empty,
    Text(String),
    Image(ClipboardImage),
}

/// Thread-safe in-memory clipboard. Useful for tests and headless harnesses.
///
/// This is the deliberate container default for test isolation; apps that
/// need the real OS clipboard install [`SystemClipboardService`] explicitly.
#[derive(Default)]
pub struct MemoryClipboardService {
    inner: Mutex<MemoryEntry>,
}

impl MemoryClipboardService {
    /// Create an empty clipboard.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(MemoryEntry::Empty),
        }
    }

    /// Wrap in an `Arc` so it's ready to drop into `ComponentServices`.
    #[must_use]
    pub fn shared() -> Arc<dyn ClipboardService> {
        Arc::new(Self::new())
    }
}

impl std::fmt::Debug for MemoryClipboardService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The inner Mutex doesn't implement Debug usefully; just print a
        // marker so callers know which backend is installed.
        f.debug_struct("MemoryClipboardService")
            .finish_non_exhaustive()
    }
}

impl ClipboardService for MemoryClipboardService {
    fn read_text(&self) -> ClipboardResult<String> {
        let guard = self
            .inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))?;
        match &*guard {
            MemoryEntry::Empty => Err(ClipboardError::Empty),
            MemoryEntry::Text(text) => Ok(text.clone()),
            MemoryEntry::Image(_) => Err(ClipboardError::WrongType),
        }
    }

    fn write_text(&self, text: &str) -> ClipboardResult<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))?;
        *guard = MemoryEntry::Text(text.to_string());
        Ok(())
    }

    fn read_image(&self) -> ClipboardResult<ClipboardImage> {
        let guard = self
            .inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))?;
        match &*guard {
            MemoryEntry::Empty => Err(ClipboardError::Empty),
            MemoryEntry::Text(_) => Err(ClipboardError::WrongType),
            MemoryEntry::Image(img) => Ok(img.clone()),
        }
    }

    fn write_image(&self, image: &ClipboardImage) -> ClipboardResult<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))?;
        *guard = MemoryEntry::Image(image.clone());
        Ok(())
    }

    fn clear(&self) -> ClipboardResult<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))?;
        *guard = MemoryEntry::Empty;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// System (OS) implementation — arboard
// ---------------------------------------------------------------------------

/// Maps an arboard error onto our backend-agnostic [`ClipboardError`].
///
/// `arboard::Error` is `#[non_exhaustive]`, so the wildcard arm is required.
fn map_arboard_error(err: arboard::Error) -> ClipboardError {
    use arboard::Error;
    match err {
        // arboard can't disambiguate "empty" from "wrong format"; treat the
        // common case (nothing to read) as Empty.
        Error::ContentNotAvailable => ClipboardError::Empty,
        Error::ClipboardNotSupported => ClipboardError::Unavailable,
        Error::ConversionFailure => ClipboardError::WrongType,
        other => ClipboardError::Backend(other.to_string()),
    }
}

/// OS-backed clipboard via `arboard`.
///
/// Holds a **long-lived** `arboard::Clipboard` behind a `Mutex`: on X11 the
/// process that set the selection must stay alive to serve it, so the
/// instance must not be dropped between calls. The `Mutex` exists because
/// arboard's operations take `&mut self` while [`ClipboardService`] methods
/// take `&self`, and it serializes access — arboard warns that parallel
/// clipboard operations can error or deadlock on some platforms.
///
/// Note for app shutdown: arboard recommends dropping the instance before
/// process exit (on X11 the `Drop` hands contents to the clipboard manager;
/// killing the process first loses the just-copied data).
pub struct SystemClipboardService {
    inner: Mutex<arboard::Clipboard>,
}

impl SystemClipboardService {
    /// Open the system clipboard. Fails when no backend is available
    /// (e.g. a headless Linux session with no display server).
    pub fn new() -> ClipboardResult<Self> {
        let clipboard = arboard::Clipboard::new().map_err(map_arboard_error)?;
        Ok(Self {
            inner: Mutex::new(clipboard),
        })
    }

    /// Open the system clipboard and wrap it for `ComponentServices`.
    pub fn shared() -> ClipboardResult<Arc<dyn ClipboardService>> {
        Ok(Arc::new(Self::new()?))
    }

    fn lock(&self) -> ClipboardResult<std::sync::MutexGuard<'_, arboard::Clipboard>> {
        self.inner
            .lock()
            .map_err(|err| ClipboardError::Backend(err.to_string()))
    }
}

impl std::fmt::Debug for SystemClipboardService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SystemClipboardService")
            .finish_non_exhaustive()
    }
}

impl ClipboardService for SystemClipboardService {
    fn read_text(&self) -> ClipboardResult<String> {
        self.lock()?.get_text().map_err(map_arboard_error)
    }

    fn write_text(&self, text: &str) -> ClipboardResult<()> {
        self.lock()?.set_text(text).map_err(map_arboard_error)
    }

    fn read_image(&self) -> ClipboardResult<ClipboardImage> {
        let image = self.lock()?.get_image().map_err(map_arboard_error)?;
        let width = u32::try_from(image.width)
            .map_err(|_| ClipboardError::Backend("image width exceeds u32".to_string()))?;
        let height = u32::try_from(image.height)
            .map_err(|_| ClipboardError::Backend("image height exceeds u32".to_string()))?;
        Ok(ClipboardImage {
            width,
            height,
            bytes: Arc::from(image.bytes.into_owned()),
        })
    }

    fn write_image(&self, image: &ClipboardImage) -> ClipboardResult<()> {
        let data = arboard::ImageData {
            width: image.width as usize,
            height: image.height as usize,
            bytes: std::borrow::Cow::Borrowed(image.bytes.as_ref()),
        };
        self.lock()?.set_image(data).map_err(map_arboard_error)
    }

    fn clear(&self) -> ClipboardResult<()> {
        self.lock()?.clear().map_err(map_arboard_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_clipboard_returns_empty_error() {
        let cb = MemoryClipboardService::new();
        assert!(matches!(cb.read_text(), Err(ClipboardError::Empty)));
        assert!(matches!(cb.read_image(), Err(ClipboardError::Empty)));
    }

    #[test]
    fn write_then_read_text_round_trips() {
        let cb = MemoryClipboardService::new();
        cb.write_text("hello world").unwrap();
        assert_eq!(cb.read_text().unwrap(), "hello world");
    }

    #[test]
    fn write_text_overwrites_previous_payload() {
        let cb = MemoryClipboardService::new();
        cb.write_text("first").unwrap();
        cb.write_text("second").unwrap();
        assert_eq!(cb.read_text().unwrap(), "second");
    }

    #[test]
    fn reading_text_after_image_write_returns_wrong_type() {
        let cb = MemoryClipboardService::new();
        let image = ClipboardImage {
            width: 1,
            height: 1,
            bytes: Arc::from(vec![0u8, 0, 0, 0xff]),
        };
        cb.write_image(&image).unwrap();
        assert!(matches!(cb.read_text(), Err(ClipboardError::WrongType)));
    }

    #[test]
    fn reading_image_after_text_write_returns_wrong_type() {
        let cb = MemoryClipboardService::new();
        cb.write_text("not an image").unwrap();
        assert!(matches!(cb.read_image(), Err(ClipboardError::WrongType)));
    }

    #[test]
    fn clear_resets_to_empty() {
        let cb = MemoryClipboardService::new();
        cb.write_text("payload").unwrap();
        cb.clear().unwrap();
        assert!(matches!(cb.read_text(), Err(ClipboardError::Empty)));
    }

    #[test]
    fn shared_returns_trait_object_pointing_at_a_memory_backend() {
        let cb = MemoryClipboardService::shared();
        cb.write_text("via Arc").unwrap();
        assert_eq!(cb.read_text().unwrap(), "via Arc");
    }

    #[test]
    fn image_round_trip_preserves_dimensions_and_bytes() {
        let cb = MemoryClipboardService::new();
        let bytes = Arc::from(vec![0xab; 16]);
        let image = ClipboardImage {
            width: 2,
            height: 2,
            bytes,
        };
        cb.write_image(&image).unwrap();
        let read = cb.read_image().unwrap();
        assert_eq!(read.width, 2);
        assert_eq!(read.height, 2);
        assert_eq!(&*read.bytes, &[0xab; 16]);
    }

    #[test]
    fn clipboard_error_display_renders_each_variant() {
        assert!(format!("{}", ClipboardError::Empty).contains("empty"));
        assert!(format!("{}", ClipboardError::WrongType).contains("different"));
        assert!(format!("{}", ClipboardError::Unavailable).contains("unavailable"));
        assert!(format!("{}", ClipboardError::Backend("oh no".to_string())).contains("oh no"));
    }

    #[test]
    fn arboard_errors_map_onto_clipboard_errors() {
        assert!(matches!(
            map_arboard_error(arboard::Error::ContentNotAvailable),
            ClipboardError::Empty
        ));
        assert!(matches!(
            map_arboard_error(arboard::Error::ClipboardNotSupported),
            ClipboardError::Unavailable
        ));
        assert!(matches!(
            map_arboard_error(arboard::Error::ConversionFailure),
            ClipboardError::WrongType
        ));
        assert!(matches!(
            map_arboard_error(arboard::Error::ClipboardOccupied),
            ClipboardError::Backend(_)
        ));
        assert!(matches!(
            map_arboard_error(arboard::Error::Unknown {
                description: "probe".to_string()
            }),
            ClipboardError::Backend(_)
        ));
    }

    // Touches the real OS clipboard, so it's #[ignore]d: CI is headless and
    // concurrent test runs would race on the single system clipboard. Run
    // manually on a machine with a display: `cargo test -p kui --
    // --ignored system_clipboard`.
    #[test]
    #[ignore = "touches the real OS clipboard; run manually"]
    fn system_clipboard_text_round_trips() {
        let cb = SystemClipboardService::new().expect("open system clipboard");
        cb.write_text("kui round-trip").unwrap();
        assert_eq!(cb.read_text().unwrap(), "kui round-trip");
        cb.clear().unwrap();
        assert!(matches!(cb.read_text(), Err(ClipboardError::Empty)));
    }

    #[test]
    #[ignore = "touches the real OS clipboard; run manually"]
    fn system_clipboard_image_round_trips() {
        let cb = SystemClipboardService::new().expect("open system clipboard");
        let image = ClipboardImage {
            width: 2,
            height: 2,
            bytes: Arc::from(vec![0xABu8; 2 * 2 * 4]),
        };
        cb.write_image(&image).unwrap();
        let read = cb.read_image().unwrap();
        assert_eq!((read.width, read.height), (2, 2));
        assert_eq!(read.bytes.len(), 2 * 2 * 4);
        assert_eq!(&*read.bytes, &[0xABu8; 16][..]);
    }
}
