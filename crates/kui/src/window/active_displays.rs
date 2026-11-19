//! The active displays, by system id, for opening a window on one
//! (`WindowOptions::display`).
//!
//! macOS reads them from CoreGraphics: plain queries that need no window,
//! no `NSApplication` and no main thread, and that change nothing. On the
//! main thread it adds what only `NSScreen` knows, each display's name and
//! visible frame (the frame less the menu bar and the Dock), again without
//! a window. Other platforms list none.

/// A rectangle in global logical points: the main display's top-left is
/// the origin and y grows down, as window positions are given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// One active display.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDisplay {
    /// The system id (`CGDirectDisplayID`), which winit's
    /// `MonitorHandle::native_id` reports for the same display.
    pub id: u32,
    /// The display's UUID (`CGDisplayCreateUUIDFromDisplayID`), which
    /// survives a re-plug where the id may not; `None` when the system
    /// gives none.
    pub uuid: Option<String>,
    /// `NSScreen.localizedName`: `None` off the main thread, or when no
    /// screen has this id.
    pub name: Option<String>,
    /// The built-in panel.
    pub built_in: bool,
    /// The main display, where a window opens when none is named.
    pub main: bool,
    /// Its bounds.
    pub bounds: DisplayBounds,
    /// `NSScreen.visibleFrame`, the part a window may cover (no menu bar,
    /// no Dock): `None` off the main thread, or when no screen has this id.
    pub visible: Option<DisplayBounds>,
    /// Its current mode's refresh rate (`CGDisplayModeGetRefreshRate`), in
    /// mHz; `None` when the mode reports none.
    pub refresh_millihertz: Option<u32>,
}

/// The most displays listed.
#[cfg(target_os = "macos")]
const MAX_DISPLAYS: usize = 16;

/// Every active display, the main one first.
#[cfg(target_os = "macos")]
pub fn active_displays() -> Vec<ActiveDisplay> {
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMode, CGError,
        CGGetActiveDisplayList, CGMainDisplayID,
    };

    let mut ids = [0_u32; MAX_DISPLAYS];
    let mut count = 0_u32;
    // SAFETY: `ids` has room for `MAX_DISPLAYS` ids and `count` is a valid
    // out-pointer; CoreGraphics writes at most that many.
    let status =
        unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        tracing::warn!(status = status.0, "CGGetActiveDisplayList failed");
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let screens = screens::read();
    let mut displays: Vec<ActiveDisplay> = ids[..(count as usize).min(MAX_DISPLAYS)]
        .iter()
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            let refresh_hz = CGDisplayCopyDisplayMode(id)
                .map_or(0.0, |mode| CGDisplayMode::refresh_rate(Some(&mode)));
            let screen = screens.iter().find(|screen| screen.id == id);
            ActiveDisplay {
                id,
                uuid: display_uuid(id),
                name: screen.map(|screen| screen.name.clone()),
                built_in: CGDisplayIsBuiltin(id),
                main: id == main,
                bounds: DisplayBounds {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                    width: bounds.size.width,
                    height: bounds.size.height,
                },
                visible: screen.map(|screen| screen.visible),
                refresh_millihertz: refresh_millihertz(refresh_hz),
            }
        })
        .collect();
    displays.sort_by_key(|display| !display.main);
    displays
}

/// Every active display: none off macOS.
#[cfg(not(target_os = "macos"))]
pub fn active_displays() -> Vec<ActiveDisplay> {
    Vec::new()
}

/// The outer size, in logical points, of a titled window whose content is
/// `content`, title bar included.
///
/// `NSWindow.frameRectForContentRect:styleMask:` gives it: what must fit a
/// display's visible frame. `None` off the main thread or off macOS.
#[cfg(target_os = "macos")]
pub fn titled_window_frame_size(content: (f64, f64)) -> Option<(f64, f64)> {
    use objc2_app_kit_03::{NSWindow, NSWindowStyleMask};
    use objc2_foundation_03::{NSPoint, NSRect, NSSize};

    let mtm = objc2_06::MainThreadMarker::new()?;
    let style = NSWindowStyleMask::Titled
        | NSWindowStyleMask::Closable
        | NSWindowStyleMask::Miniaturizable
        | NSWindowStyleMask::Resizable;
    let frame = NSWindow::frameRectForContentRect_styleMask(
        NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(content.0, content.1)),
        style,
        mtm,
    );
    Some((frame.size.width, frame.size.height))
}

/// The outer size of a titled window: unknown off macOS.
#[cfg(not(target_os = "macos"))]
pub fn titled_window_frame_size(content: (f64, f64)) -> Option<(f64, f64)> {
    let _ = content;
    None
}

/// A display's UUID as `CFUUIDCreateString` formats it, upper-case hex in
/// 8-4-4-4-12 groups; `None` for a display the system gives none.
#[cfg(target_os = "macos")]
pub(crate) fn display_uuid(id: u32) -> Option<String> {
    use std::ffi::c_void;

    #[repr(C)]
    struct CfUuidBytes([u8; 16]);

    // ColorSync declares it; ApplicationServices re-exports ColorSync, as
    // winit links it for the same call.
    #[link(name = "ApplicationServices", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFUUIDGetUUIDBytes(uuid: *const c_void) -> CfUuidBytes;
        fn CFRelease(object: *const c_void);
    }

    // SAFETY: a plain query; it returns a +1 CFUUID, or null for an id
    // with no display.
    let uuid = unsafe { CGDisplayCreateUUIDFromDisplayID(id) };
    if uuid.is_null() {
        return None;
    }
    // SAFETY: `uuid` is the live CFUUID created above, released once here.
    let bytes = unsafe {
        let bytes = CFUUIDGetUUIDBytes(uuid);
        CFRelease(uuid);
        bytes.0
    };
    Some(format_uuid(bytes))
}

/// A UUID's bytes in `CFUUIDCreateString`'s format.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn format_uuid(bytes: [u8; 16]) -> String {
    let hex = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .fold(String::with_capacity(8), |mut text, byte| {
                use std::fmt::Write;
                let _ = write!(text, "{byte:02X}");
                text
            })
    };
    format!(
        "{}-{}-{}-{}-{}",
        hex(0..4),
        hex(4..6),
        hex(6..8),
        hex(8..10),
        hex(10..16)
    )
}

/// A mode's refresh rate in Hz as mHz, `None` for a mode that reports none
/// (0, or not a finite positive rate).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn refresh_millihertz(hz: f64) -> Option<u32> {
    (hz.is_finite() && hz > 0.0 && hz < f64::from(u32::MAX) / 1_000.0)
        .then(|| (hz * 1_000.0).round() as u32)
}

/// A rectangle in AppKit's screen coordinates (origin at the bottom-left
/// of the menu-bar screen, y up) in global top-left coordinates, where
/// `primary_height` is the menu-bar screen's height.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn flipped(x: f64, y: f64, width: f64, height: f64, primary_height: f64) -> DisplayBounds {
    DisplayBounds {
        x,
        y: primary_height - (y + height),
        width,
        height,
    }
}

/// What `NSScreen` adds to the CoreGraphics listing (main thread only).
#[cfg(target_os = "macos")]
mod screens {
    use super::{DisplayBounds, flipped};

    pub(super) struct Screen {
        pub(super) id: u32,
        pub(super) name: String,
        pub(super) visible: DisplayBounds,
    }

    /// Every screen's id, name and visible frame; none off the main thread.
    pub(super) fn read() -> Vec<Screen> {
        use objc2_app_kit_03::NSScreen;
        use objc2_foundation_03::{NSNumber, NSString};

        let Some(mtm) = objc2_06::MainThreadMarker::new() else {
            return Vec::new();
        };
        let screens = NSScreen::screens(mtm);
        // AppKit's coordinates count from the bottom of the first screen,
        // the one with the menu bar.
        let Some(primary_height) = screens.firstObject().map(|first| first.frame().size.height)
        else {
            return Vec::new();
        };
        let key = NSString::from_str("NSScreenNumber");
        screens
            .iter()
            .filter_map(|screen| {
                let number = screen.deviceDescription().objectForKey(&key)?;
                let id = number.downcast_ref::<NSNumber>()?.unsignedIntValue();
                let visible = screen.visibleFrame();
                Some(Screen {
                    id,
                    name: screen.localizedName().to_string(),
                    visible: flipped(
                        visible.origin.x,
                        visible.origin.y,
                        visible.size.width,
                        visible.size.height,
                        primary_height,
                    ),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mode_rate_reads_in_millihertz_or_not_at_all() {
        assert_eq!(refresh_millihertz(120.0), Some(120_000));
        assert_eq!(refresh_millihertz(59.94), Some(59_940));
        assert_eq!(refresh_millihertz(0.0), None, "a mode with no rate");
        assert_eq!(refresh_millihertz(f64::NAN), None);
        assert_eq!(refresh_millihertz(-60.0), None);
    }

    #[test]
    fn a_uuid_reads_as_core_foundation_formats_it() {
        let bytes = [
            0x37, 0xD8, 0x83, 0x2A, 0x2D, 0x66, 0x02, 0xCA, 0xB9, 0xF7, 0x8F, 0x30, 0xA3, 0x01,
            0xB2, 0x30,
        ];
        assert_eq!(format_uuid(bytes), "37D8832A-2D66-02CA-B9F7-8F30A301B230");
    }

    /// AppKit counts y up from the menu-bar screen's bottom; window
    /// positions count it down from that screen's top.
    #[test]
    fn an_appkit_frame_flips_to_top_left_coordinates() {
        // The 982 pt panel's visible frame below a 33 pt menu bar.
        assert_eq!(
            flipped(0.0, 0.0, 1512.0, 949.0, 982.0),
            DisplayBounds {
                x: 0.0,
                y: 33.0,
                width: 1512.0,
                height: 949.0,
            }
        );
        // A display above the panel's top edge.
        assert_eq!(flipped(1512.0, 900.0, 2560.0, 1440.0, 982.0).y, -1358.0);
    }

    /// The listing reads the machine's displays: whatever it finds, the
    /// main one comes first and is the only main one. A machine with no
    /// display (a headless runner) lists none.
    #[test]
    fn the_main_display_comes_first() {
        let displays = active_displays();
        if let Some(first) = displays.first() {
            assert!(first.main, "{displays:?}");
        }
        assert!(displays.iter().filter(|display| display.main).count() <= 1);
        let mut ids: Vec<u32> = displays.iter().map(|display| display.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), displays.len(), "each display once");
    }
}
