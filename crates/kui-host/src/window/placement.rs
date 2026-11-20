//! Serializable window placement and monitor identity.

use serde::{Deserialize, Serialize};

/// A window's logical position on the desktop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPosition {
    /// X coordinate.
    pub x: i32,
    /// Y coordinate.
    pub y: i32,
}

impl WindowPosition {
    /// Create a new logical window position.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Logical size for a desktop window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowLogicalSize {
    /// Width in KUI logical pixels.
    pub width: u32,
    /// Height in KUI logical pixels.
    pub height: u32,
}

impl WindowLogicalSize {
    /// Create a positive logical window size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width: sanitize_dimension(width),
            height: sanitize_dimension(height),
        }
    }
}

/// Physical position for monitor identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPhysicalPosition {
    /// X coordinate in physical desktop pixels.
    pub x: i32,
    /// Y coordinate in physical desktop pixels.
    pub y: i32,
}

impl WindowPhysicalPosition {
    /// Create a physical desktop position.
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Physical size for monitor identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowPhysicalSize {
    /// Width in physical pixels.
    pub width: u32,
    /// Height in physical pixels.
    pub height: u32,
}

impl WindowPhysicalSize {
    /// Create a positive physical size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            width: sanitize_dimension(width),
            height: sanitize_dimension(height),
        }
    }
}

/// Stable-enough monitor identity for restoring a window on the same display.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowMonitorIdentity {
    /// Human-readable monitor name, when the platform provides one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Monitor top-left in physical desktop pixels.
    pub physical_position: WindowPhysicalPosition,
    /// Monitor size in physical pixels.
    pub physical_size: WindowPhysicalSize,
    /// Monitor scale factor used to map logical and physical pixels.
    pub scale_factor: f64,
}

impl WindowMonitorIdentity {
    /// Create a monitor identity from platform monitor metadata.
    pub fn new(
        name: Option<String>,
        physical_position: WindowPhysicalPosition,
        physical_size: WindowPhysicalSize,
        scale_factor: f64,
    ) -> Self {
        Self {
            name,
            physical_position,
            physical_size,
            scale_factor: sanitize_scale_factor(scale_factor),
        }
    }

    pub fn match_score(&self, saved: &Self) -> u8 {
        let same_name = self.name.is_some() && self.name == saved.name;
        let same_position = self.physical_position == saved.physical_position;
        let same_size = self.physical_size == saved.physical_size;
        let same_scale = (self.scale_factor - saved.scale_factor).abs() <= f64::EPSILON;

        if same_name && same_position && same_size && same_scale {
            5
        } else if same_name && same_size {
            4
        } else if same_position && same_size {
            3
        } else if same_name {
            2
        } else {
            u8::from(same_size && same_scale)
        }
    }

    fn logical_bounds(&self) -> LogicalMonitorBounds {
        let scale = sanitize_scale_factor(self.scale_factor);
        LogicalMonitorBounds {
            x: f64::from(self.physical_position.x) / scale,
            y: f64::from(self.physical_position.y) / scale,
            width: f64::from(self.physical_size.width) / scale,
            height: f64::from(self.physical_size.height) / scale,
        }
    }
}

/// OS presentation state for a desktop window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum WindowPresentation {
    /// Regular window with app-controlled size and position.
    #[default]
    Windowed,
    /// OS maximized or zoomed state.
    Maximized,
    /// OS fullscreen state.
    Fullscreen,
}

/// Restorable window placement in app-logical units plus monitor identity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPlacement {
    /// Logical window size.
    pub logical_size: WindowLogicalSize,
    /// Logical outer window position, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub position: Option<WindowPosition>,
    /// Monitor identity, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monitor: Option<WindowMonitorIdentity>,
    /// Window presentation state.
    #[serde(default)]
    pub presentation: WindowPresentation,
}

impl WindowPlacement {
    /// Create a regular windowed placement with a logical size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self {
            logical_size: WindowLogicalSize::new(width, height),
            position: None,
            monitor: None,
            presentation: WindowPresentation::Windowed,
        }
    }

    /// Return this placement with a logical position.
    pub const fn with_position(mut self, position: WindowPosition) -> Self {
        self.position = Some(position);
        self
    }

    /// Return this placement with monitor identity.
    pub fn with_monitor(mut self, monitor: WindowMonitorIdentity) -> Self {
        self.monitor = Some(monitor);
        self
    }

    /// Return this placement with presentation state.
    pub const fn with_presentation(mut self, presentation: WindowPresentation) -> Self {
        self.presentation = presentation;
        self
    }

    /// Return a copy whose position is clamped inside the monitor's logical bounds.
    pub fn clamped_to_monitor(&self, monitor: &WindowMonitorIdentity) -> Self {
        let Some(position) = self.position else {
            return self.clone();
        };

        let bounds = monitor.logical_bounds();
        let max_x = bounds.x + (bounds.width - f64::from(self.logical_size.width)).max(0.0);
        let max_y = bounds.y + (bounds.height - f64::from(self.logical_size.height)).max(0.0);
        let clamped_x = f64::from(position.x).clamp(bounds.x, max_x).round() as i32;
        let clamped_y = f64::from(position.y).clamp(bounds.y, max_y).round() as i32;

        Self {
            position: Some(WindowPosition::new(clamped_x, clamped_y)),
            monitor: Some(monitor.clone()),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LogicalMonitorBounds {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

const fn sanitize_dimension(value: u32) -> u32 {
    if value == 0 { 1 } else { value }
}

fn sanitize_scale_factor(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(name: &str, x: i32, y: i32, width: u32, height: u32) -> WindowMonitorIdentity {
        WindowMonitorIdentity::new(
            Some(name.to_string()),
            WindowPhysicalPosition::new(x, y),
            WindowPhysicalSize::new(width, height),
            1.0,
        )
    }

    #[test]
    fn logical_and_physical_sizes_are_sanitized() {
        assert_eq!(WindowLogicalSize::new(0, 0), WindowLogicalSize::new(1, 1));
        assert_eq!(WindowPhysicalSize::new(0, 0), WindowPhysicalSize::new(1, 1));
    }

    #[test]
    fn monitor_match_score_prefers_exact_identity() {
        let saved = monitor("Studio", 0, 0, 2560, 1440);
        let exact = monitor("Studio", 0, 0, 2560, 1440);
        let renamed = monitor("Other", 0, 0, 2560, 1440);
        let same_name = monitor("Studio", 2560, 0, 1920, 1080);

        assert!(exact.match_score(&saved) > renamed.match_score(&saved));
        assert!(renamed.match_score(&saved) > same_name.match_score(&saved));
    }

    #[test]
    fn placement_clamps_to_monitor_logical_bounds() {
        let monitor = monitor("Main", 0, 0, 1000, 800);
        let placement = WindowPlacement::new(400, 300).with_position(WindowPosition::new(900, 700));

        let clamped = placement.clamped_to_monitor(&monitor);

        assert_eq!(clamped.position, Some(WindowPosition::new(600, 500)));
        assert_eq!(clamped.monitor, Some(monitor));
    }

    #[test]
    fn placement_clamps_large_windows_to_monitor_origin() {
        let monitor = monitor("Main", 100, 200, 500, 400);
        let placement = WindowPlacement::new(800, 600).with_position(WindowPosition::new(700, 900));

        let clamped = placement.clamped_to_monitor(&monitor);

        assert_eq!(clamped.position, Some(WindowPosition::new(100, 200)));
    }

    #[test]
    fn retina_monitor_clamps_against_logical_bounds() {
        let monitor = WindowMonitorIdentity::new(
            Some("Retina".to_string()),
            WindowPhysicalPosition::new(0, 0),
            WindowPhysicalSize::new(2000, 1200),
            2.0,
        );
        let placement = WindowPlacement::new(400, 300).with_position(WindowPosition::new(900, 500));

        let clamped = placement.clamped_to_monitor(&monitor);

        assert_eq!(clamped.position, Some(WindowPosition::new(600, 300)));
    }
}
