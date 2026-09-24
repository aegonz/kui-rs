//! Clock widget for displaying time in configurable timezones.
//!
//! This widget displays the current time with automatic updates and
//! responsive font sizing based on available space.
//!
//! # Example
//!
//! ```ignore
//! use widget_clock::{ClockWidget, ClockWidgetOptions};
//!
//! let clock = ClockWidget::default_clock().unwrap();
//! ```

use jiff::{Timestamp, tz::TimeZone};
use kui::frame::Lane;
use kui::layout::{Rect, Size, SizeClass};
use kui::lifecycle::{CancellableTask, MountContext};
use kui::state::Observable;
use kui::{AnyView, TextView};
use kui_dashboard::WidgetId;

mod time;

use self::time::{bundled_time_zone, format_time_at, next_second_deadline};

/// Options for configuring a clock widget.
#[derive(Clone)]
pub struct ClockWidgetOptions {
    /// Timezone to display.
    pub timezone: TimeZone,
    /// Format string for time display (Jiff strtime format).
    pub format: &'static str,
    /// Font scale relative to min(width, height).
    pub font_scale: f32,
    /// Minimum font size in pixels.
    pub min_font_size: f32,
    /// Maximum font size in pixels.
    pub max_font_size: f32,
}

/// A clock widget that displays the current time.
///
/// The clock automatically updates every second and adapts its font size
/// to the available space.
pub struct ClockWidget {
    id: WidgetId,
    options: ClockWidgetOptions,
    current_time: Observable<String>,
    font_size: f32,
    task: Option<CancellableTask<()>>,
    h_size_class: SizeClass,
    v_size_class: SizeClass,
}

impl ClockWidget {
    /// Create a new clock widget with the given options.
    pub fn new(options: ClockWidgetOptions) -> Result<Self, jiff::Error> {
        Self::new_at(options, Timestamp::now())
    }

    fn new_at(options: ClockWidgetOptions, timestamp: Timestamp) -> Result<Self, jiff::Error> {
        let initial_time = format_time_at(timestamp, &options.timezone, options.format)?;
        Ok(Self {
            id: WidgetId::next(),
            options,
            current_time: Observable::new(initial_time),
            font_size: 16.0,
            task: None,
            h_size_class: SizeClass::Regular,
            v_size_class: SizeClass::Regular,
        })
    }

    /// Create a clock widget with default options.
    pub fn default_clock() -> Result<Self, jiff::Error> {
        Self::new(ClockWidgetOptions {
            timezone: bundled_time_zone("America/New_York")?,
            format: "%I:%M:%S %p",
            font_scale: 0.15,
            min_font_size: 12.0,
            max_font_size: 72.0,
        })
    }

    /// Get the widget's unique identifier.
    pub const fn id(&self) -> WidgetId {
        self.id
    }

    /// Get a view representation of this clock.
    pub fn view(&self) -> Box<dyn AnyView> {
        let time_str = self.current_time.peek();
        Box::new(TextView::new(time_str).font_size(self.font_size).centered())
    }

    /// Get the minimum size for this widget.
    pub const fn min_size(&self) -> Size {
        Size::new(100.0, 50.0)
    }

    /// Called when the widget is mounted.
    pub fn on_mount(&mut self, ctx: &mut MountContext) {
        let timezone = self.options.timezone.clone();
        let format = self.options.format;
        let current_time = self.current_time.clone();
        let redraw = ctx.redraw().clone();

        self.task = Some(ctx.spawn_cancellable_with_token(move |cancel| async move {
            loop {
                let timestamp = Timestamp::now();
                let deadline = next_second_deadline(timestamp, tokio::time::Instant::now());
                let time_str = format_time_at(timestamp, &timezone, format)
                    .expect("ClockWidget::new validates the strtime format");
                current_time.set(time_str);
                redraw.notify(Lane::Rebuild);

                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep_until(deadline) => {}
                }
            }
        }));
    }

    /// Called when the widget is unmounted.
    pub fn on_unmount(&mut self) {
        if let Some(task) = self.task.take() {
            task.cancel();
        }
    }

    /// Called when the widget's bounds change.
    pub fn on_bounds_changed(&mut self, bounds: Rect) {
        self.font_size = self.compute_font_size(bounds);
    }

    /// Called when size class changes.
    pub fn on_size_class_changed(&mut self, horizontal: SizeClass, vertical: SizeClass) -> bool {
        let changed = self.h_size_class != horizontal || self.v_size_class != vertical;
        self.h_size_class = horizontal;
        self.v_size_class = vertical;
        changed
    }

    /// Get the widget's title.
    pub const fn title(&self) -> &'static str {
        "Clock"
    }

    /// Compute font size from bounds.
    fn compute_font_size(&self, bounds: Rect) -> f32 {
        let min_dimension = bounds.width().min(bounds.height());
        let scaled = min_dimension * self.options.font_scale;
        scaled.clamp(self.options.min_font_size, self.options.max_font_size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clock_widget_new() {
        let clock = ClockWidget::new(ClockWidgetOptions {
            timezone: TimeZone::UTC,
            format: "%H:%M:%S",
            font_scale: 0.15,
            min_font_size: 12.0,
            max_font_size: 72.0,
        })
        .unwrap();
        assert_eq!(clock.font_size, 16.0);
        assert_eq!(clock.h_size_class, SizeClass::Regular);
    }

    #[test]
    fn test_clock_widget_new_rejects_invalid_format() {
        let result = ClockWidget::new(ClockWidgetOptions {
            timezone: TimeZone::UTC,
            format: "%",
            font_scale: 0.15,
            min_font_size: 12.0,
            max_font_size: 72.0,
        });

        assert!(result.is_err());
    }

    #[test]
    fn test_clock_widget_compute_font_size() {
        let clock = ClockWidget::default_clock().unwrap();

        // Small bounds - should clamp to min
        let small = clock.compute_font_size(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));
        assert!((small - 12.0).abs() < 0.001);

        // Large bounds - should clamp to max
        let large = clock.compute_font_size(Rect::from_xywh(0.0, 0.0, 1000.0, 1000.0));
        assert!((large - 72.0).abs() < 0.001);

        // Medium bounds - should scale
        let medium = clock.compute_font_size(Rect::from_xywh(0.0, 0.0, 200.0, 200.0));
        assert!((medium - 30.0).abs() < 0.001); // 200 * 0.15 = 30
    }

    #[test]
    fn test_clock_widget_min_size() {
        let clock = ClockWidget::default_clock().unwrap();
        let min = clock.min_size();
        assert_eq!(min.width, 100.0);
        assert_eq!(min.height, 50.0);
    }

    #[test]
    fn test_clock_widget_title() {
        let clock = ClockWidget::default_clock().unwrap();
        assert_eq!(clock.title(), "Clock");
    }

    #[test]
    fn test_clock_widget_on_bounds_changed() {
        let mut clock = ClockWidget::default_clock().unwrap();
        clock.on_bounds_changed(Rect::from_xywh(0.0, 0.0, 300.0, 300.0));
        assert!((clock.font_size - 45.0).abs() < 0.001); // 300 * 0.15 = 45
    }

    #[test]
    fn test_clock_widget_on_size_class_changed() {
        let mut clock = ClockWidget::default_clock().unwrap();

        // No change
        let changed = clock.on_size_class_changed(SizeClass::Regular, SizeClass::Regular);
        assert!(!changed);

        // Change horizontal
        let changed = clock.on_size_class_changed(SizeClass::Compact, SizeClass::Regular);
        assert!(changed);
        assert_eq!(clock.h_size_class, SizeClass::Compact);

        // Change vertical
        let changed = clock.on_size_class_changed(SizeClass::Compact, SizeClass::Expanded);
        assert!(changed);
        assert_eq!(clock.v_size_class, SizeClass::Expanded);
    }

    #[test]
    fn clock_widget_new_at_is_deterministic() {
        let options = ClockWidgetOptions {
            timezone: jiff::tz::TimeZone::UTC,
            format: "%H:%M:%S",
            font_scale: 0.15,
            min_font_size: 12.0,
            max_font_size: 72.0,
        };
        let timestamp = "2024-07-15T20:24:59Z".parse().unwrap();

        let clock = ClockWidget::new_at(options, timestamp).unwrap();

        assert_eq!(clock.current_time.peek(), "20:24:59");
    }
}
