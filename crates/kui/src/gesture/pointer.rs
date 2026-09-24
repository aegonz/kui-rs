//! Pointer tracking for gesture recognition.
//!
//! Tracks the state of all active pointers (mouse buttons, touch points)
//! for use by gesture recognizers.

use std::time::Instant;

use rustc_hash::FxHashMap;

use crate::input::MouseButton;
use crate::layout::Point;

/// Unique identifier for a pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PointerId(pub u32);

impl PointerId {
    /// The primary mouse pointer.
    pub const MOUSE: PointerId = PointerId(0);

    /// Create a pointer ID for a mouse button.
    pub fn mouse_button(button: MouseButton) -> Self {
        match button {
            MouseButton::Left => Self::MOUSE,
            MouseButton::Right => Self(10),
            MouseButton::Middle => Self(11),
            MouseButton::Back => Self(12),
            MouseButton::Forward => Self(13),
            MouseButton::Other(id) => Self(u32::from(id) + 16),
        }
    }

    /// Create a pointer ID for a touch point.
    pub fn touch(index: u32) -> Self {
        // Touch IDs start at 1 to avoid collision with mouse
        PointerId(index + 1)
    }
}

/// State of a single pointer.
#[derive(Debug, Clone)]
pub struct Pointer {
    /// Unique ID of this pointer.
    pub id: PointerId,
    /// Whether the pointer is currently pressed.
    pub pressed: bool,
    /// Current position.
    pub position: Point,
    /// Position when first pressed.
    pub press_position: Point,
    /// Time when first pressed.
    pub press_time: Instant,
    /// Previous position (for velocity calculation).
    pub previous_position: Point,
    /// Time of previous position.
    pub previous_time: Instant,
    /// Time of the current pointer position.
    pub current_time: Instant,
}

impl Pointer {
    /// Create a new pointer at the given position.
    pub fn new(id: PointerId, position: Point) -> Self {
        let now = Instant::now();
        Self::new_at(id, position, now)
    }

    /// Create a new pointer at the given position and timestamp.
    pub fn new_at(id: PointerId, position: Point, now: Instant) -> Self {
        Self {
            id,
            pressed: false,
            position,
            press_position: position,
            press_time: now,
            previous_position: position,
            previous_time: now,
            current_time: now,
        }
    }

    /// Update the pointer position.
    pub fn update_position(&mut self, position: Point) {
        self.update_position_at(position, Instant::now());
    }

    /// Update the pointer position at an event timestamp.
    pub fn update_position_at(&mut self, position: Point, now: Instant) {
        self.previous_position = self.position;
        self.previous_time = self.current_time;
        self.current_time = now;
        self.position = position;
    }

    /// Mark the pointer as pressed.
    pub fn press(&mut self, position: Point) {
        self.press_at(position, Instant::now());
    }

    /// Mark the pointer as pressed at an event timestamp.
    pub fn press_at(&mut self, position: Point, now: Instant) {
        self.pressed = true;
        self.position = position;
        self.press_position = position;
        self.press_time = now;
        self.previous_position = position;
        self.previous_time = self.press_time;
        self.current_time = now;
    }

    /// Mark the pointer as released.
    pub fn release(&mut self) {
        self.release_at(Instant::now());
    }

    /// Mark the pointer as released at an event timestamp.
    pub fn release_at(&mut self, now: Instant) {
        self.pressed = false;
        self.current_time = now;
    }

    /// Calculate the total distance dragged.
    pub fn drag_distance(&self) -> f32 {
        let dx = self.position.x - self.press_position.x;
        let dy = self.position.y - self.press_position.y;
        (dx * dx + dy * dy).sqrt()
    }

    /// Calculate the current velocity in units per second.
    pub fn velocity(&self) -> Point {
        let dt = self
            .current_time
            .saturating_duration_since(self.previous_time)
            .as_secs_f32();
        if dt < 0.001 {
            return Point::ZERO;
        }

        let dx = self.position.x - self.previous_position.x;
        let dy = self.position.y - self.previous_position.y;
        Point::new(dx / dt, dy / dt)
    }

    /// Get the duration since the pointer was pressed.
    pub fn press_duration(&self) -> std::time::Duration {
        Instant::now().saturating_duration_since(self.press_time)
    }

    /// Get the duration between press and the supplied event timestamp.
    pub fn press_duration_at(&self, now: Instant) -> std::time::Duration {
        now.saturating_duration_since(self.press_time)
    }
}

/// Tracks all active pointers.
#[derive(Debug, Default)]
pub struct PointerTracker {
    pointers: FxHashMap<PointerId, Pointer>,
}

impl PointerTracker {
    /// Create a new pointer tracker.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get a pointer by ID.
    pub fn get(&self, id: PointerId) -> Option<&Pointer> {
        self.pointers.get(&id)
    }

    /// Get a mutable pointer by ID.
    pub fn get_mut(&mut self, id: PointerId) -> Option<&mut Pointer> {
        self.pointers.get_mut(&id)
    }

    /// Update pointer position, creating it if needed.
    pub fn update_position(&mut self, id: PointerId, position: Point) {
        self.update_position_at(id, position, Instant::now());
    }

    /// Update pointer position at an event timestamp, creating it if needed.
    pub fn update_position_at(&mut self, id: PointerId, position: Point, now: Instant) {
        self.pointers
            .entry(id)
            .or_insert_with(|| Pointer::new_at(id, position, now))
            .update_position_at(position, now);
    }

    /// Handle pointer press.
    pub fn press(&mut self, id: PointerId, position: Point) {
        self.press_at(id, position, Instant::now());
    }

    /// Handle pointer press at an event timestamp.
    pub fn press_at(&mut self, id: PointerId, position: Point, now: Instant) {
        self.pointers
            .entry(id)
            .or_insert_with(|| Pointer::new_at(id, position, now))
            .press_at(position, now);
    }

    /// Handle pointer release.
    pub fn release(&mut self, id: PointerId) {
        self.release_at(id, Instant::now());
    }

    /// Handle pointer release at an event timestamp.
    pub fn release_at(&mut self, id: PointerId, now: Instant) {
        if let Some(pointer) = self.pointers.get_mut(&id) {
            pointer.release_at(now);
        }
    }

    /// Remove a pointer.
    pub fn remove(&mut self, id: PointerId) -> Option<Pointer> {
        self.pointers.remove(&id)
    }

    /// Get all pressed pointers.
    pub fn pressed_pointers(&self) -> impl Iterator<Item = &Pointer> {
        self.pointers.values().filter(|p| p.pressed)
    }

    /// Get the number of pressed pointers.
    pub fn pressed_count(&self) -> usize {
        self.pointers.values().filter(|p| p.pressed).count()
    }

    /// Clear all pointers.
    pub fn clear(&mut self) {
        self.pointers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pointer_id() {
        assert_eq!(PointerId::MOUSE, PointerId(0));
        assert_eq!(PointerId::touch(0), PointerId(1));
        assert_eq!(PointerId::touch(1), PointerId(2));
    }

    #[test]
    fn test_pointer_new() {
        let pointer = Pointer::new(PointerId::MOUSE, Point::new(100.0, 200.0));
        assert_eq!(pointer.id, PointerId::MOUSE);
        assert!(!pointer.pressed);
        assert_eq!(pointer.position, Point::new(100.0, 200.0));
    }

    #[test]
    fn test_pointer_press_release() {
        let mut pointer = Pointer::new(PointerId::MOUSE, Point::ZERO);

        pointer.press(Point::new(50.0, 50.0));
        assert!(pointer.pressed);
        assert_eq!(pointer.press_position, Point::new(50.0, 50.0));

        pointer.release();
        assert!(!pointer.pressed);
    }

    #[test]
    fn test_pointer_drag_distance() {
        let mut pointer = Pointer::new(PointerId::MOUSE, Point::ZERO);
        pointer.press(Point::new(0.0, 0.0));
        pointer.update_position(Point::new(3.0, 4.0));

        assert!((pointer.drag_distance() - 5.0).abs() < 0.001);
    }

    #[test]
    fn test_tracker_basic() {
        let mut tracker = PointerTracker::new();

        tracker.press(PointerId::MOUSE, Point::new(100.0, 100.0));
        assert_eq!(tracker.pressed_count(), 1);

        let pointer = tracker.get(PointerId::MOUSE).unwrap();
        assert!(pointer.pressed);
        assert_eq!(pointer.position, Point::new(100.0, 100.0));

        tracker.release(PointerId::MOUSE);
        assert_eq!(tracker.pressed_count(), 0);
    }

    #[test]
    fn test_tracker_multiple_pointers() {
        let mut tracker = PointerTracker::new();

        tracker.press(PointerId::touch(0), Point::new(100.0, 100.0));
        tracker.press(PointerId::touch(1), Point::new(200.0, 200.0));
        assert_eq!(tracker.pressed_count(), 2);

        tracker.release(PointerId::touch(0));
        assert_eq!(tracker.pressed_count(), 1);
    }
}
