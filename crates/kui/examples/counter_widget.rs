//! Counter Widget Example
//!
//! This example demonstrates kui framework features with a working counter app:
//!
//! Run with logging:
//! ```bash
//! RUST_LOG=debug cargo run --example counter_widget
//! ```
//!
//! ## Features Demonstrated
//!
//! - **Layouts**: `VStack`, `HStack`, `ZStack`, `Spacer`
//! - **Primitives**: `RectView`, `TextView`, `CircleView`
//! - **Composites**: `Button` with `ButtonStyle`
//! - **State**: `Observable<T>` for shared/async state with auto-redraw
//! - **Modifiers**: `.padding()`, `.tooltip()`
//! - **Data Views**: `ForEach` for lists, `If` for conditionals
//!
//! ## Observable API
//!
//! Observable is perfect for shared state that needs to trigger redraws:
//!
//! ```ignore
//! // Create state
//! let counter = Observable::new(0);
//!
//! // Read without tracking outside a view.
//! let value = counter.peek();
//! // Inside `Reactive::scope`, use `ctx.read(&counter)` to track it.
//!
//! // Update value - auto-triggers redraw!
//! counter.set(value + 1);
//! ```
//!
//! ## Run
//!
//! ```bash
//! cargo run --example counter_widget
//! ```

use kui::state::Observable;
use kui::{
    App, Button, CircleView, Color, ForEach, HStack, If, LayoutModifiers, Reactive,
    ReactiveContext, RectView, Spacer, Stroke, TextView, VStack, VisualModifiers,
    WindowInstancePolicy, WindowOpenRequest, WindowOptions, ZStack,
};
use tracing::{debug, info};

// ============================================================================
// Theme Configuration
// ============================================================================

/// Custom theme colors for our counter widget.
#[derive(Clone)]
pub struct CounterTheme {
    pub background: Color,
    pub border: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub accent: Color,
    pub success: Color,
    pub danger: Color,
}

impl Default for CounterTheme {
    fn default() -> Self {
        Self {
            background: Color::rgb(0x1e, 0x1e, 0x2e), // Catppuccin Base
            border: Color::rgb(0x45, 0x47, 0x5a),     // Catppuccin Surface1
            text_primary: Color::rgb(0xcd, 0xd6, 0xf4), // Catppuccin Text
            text_secondary: Color::rgb(0xa6, 0xad, 0xc8), // Catppuccin Subtext0
            accent: Color::rgb(0x89, 0xb4, 0xfa),     // Catppuccin Blue
            success: Color::rgb(0xa6, 0xe3, 0xa1),    // Catppuccin Green
            danger: Color::rgb(0xf3, 0x8b, 0xa8),     // Catppuccin Red
        }
    }
}

// ============================================================================
// Application Entry Point
// ============================================================================

// Sequential demo program: tracing setup, app wiring, channels, root
// view assembly. Splitting `main()` of a single-file example would
// fragment the read-once flow shown to new users.
#[allow(clippy::too_many_lines)]
fn main() {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("counter_widget=debug".parse().unwrap())
                .add_directive("kui=debug".parse().unwrap()),
        )
        .init();

    info!("Starting counter widget example");

    // Create Observable state - cloneable handles, auto-triggers redraw!
    let counter = Observable::new(0i32);
    let history = Observable::new(Vec::<String>::new());
    let theme = CounterTheme::default();

    info!("Initial counter value: {}", counter.peek());

    // Run the app
    App::new()
        .window_scene("counter", WindowInstancePolicy::Singleton, {
            let counter = counter.clone();
            let history = history.clone();
            let theme = theme.clone();
            move |_session| {
                let counter = counter.clone();
                let history = history.clone();
                let theme = theme.clone();
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let count_value = ctx.read(&counter);
                    let history_entries: Vec<String> = ctx.read(&history);

                    debug!("Reactive scope rebuilt, counter = {}", count_value);

                    // Clone Observable handles for button callbacks.
                    let counter_inc = counter.clone();
                    let counter_dec = counter.clone();
                    let counter_reset = counter.clone();
                    let history_inc = history.clone();
                    let history_dec = history.clone();
                    let history_reset = history.clone();

                    debug!(
                        history_len = history_entries.len(),
                        history_empty = history_entries.is_empty(),
                        "Reactive scope: history state"
                    );

                    // Build the view tree
                    ZStack::new((
                        // Background with rounded corners
                        RectView::new()
                            .fill(theme.background)
                            .stroke(Stroke::new(theme.border, 2.0))
                            .corner_radius(12.0),
                        // Content
                        VStack::new((
                            // Header with tooltip
                            TextView::new("Counter")
                                .font_size(24.0)
                                .color(theme.text_primary)
                                .tooltip("A kui framework demonstration"),
                            Spacer::min(16.0),
                            // Large counter display
                            TextView::new(format!("{}", count_value))
                                .font_size(72.0)
                                .color(theme.accent),
                            Spacer::min(24.0),
                            // Button row
                            HStack::new((
                                // Decrement button
                                Button::text("-").on_click(move || {
                                    let current = counter_dec.peek();
                                    info!("Decrement clicked! {} -> {}", current, current - 1);
                                    counter_dec.set(current - 1);
                                    history_dec.update(|h| {
                                        h.push(format!("Decremented to {}", current - 1));
                                        if h.len() > 5 {
                                            h.remove(0);
                                        }
                                    });
                                }),
                                Spacer::min(12.0),
                                // Increment button (primary style)
                                Button::text("+").primary().on_click(move || {
                                    let current = counter_inc.peek();
                                    info!("Increment clicked! {} -> {}", current, current + 1);
                                    counter_inc.set(current + 1);
                                    history_inc.update(|h| {
                                        h.push(format!("Incremented to {}", current + 1));
                                        if h.len() > 5 {
                                            h.remove(0);
                                        }
                                    });
                                }),
                                Spacer::min(12.0),
                                // Reset button (destructive style)
                                Button::text("Reset").destructive().on_click(move || {
                                    info!("Reset clicked!");
                                    counter_reset.set(0);
                                    history_reset.update(|h| {
                                        h.push("Reset to 0".to_string());
                                        if h.len() > 5 {
                                            h.remove(0);
                                        }
                                    });
                                }),
                            ))
                            .spacing(4.0),
                            Spacer::min(20.0),
                            // Status indicator
                            HStack::new((
                                CircleView::new()
                                    .fill(match count_value.cmp(&0) {
                                        std::cmp::Ordering::Greater => theme.success,
                                        std::cmp::Ordering::Less => theme.danger,
                                        std::cmp::Ordering::Equal => theme.text_secondary,
                                    })
                                    .radius(8.0),
                                Spacer::min(8.0),
                                TextView::new(match count_value.cmp(&0) {
                                    std::cmp::Ordering::Greater => "Positive",
                                    std::cmp::Ordering::Less => "Negative",
                                    std::cmp::Ordering::Equal => "Zero",
                                })
                                .font_size(14.0)
                                .color(theme.text_secondary),
                            ))
                            .spacing(4.0),
                            Spacer::min(24.0),
                            // History section
                            TextView::new("History")
                                .font_size(16.0)
                                .color(theme.text_secondary),
                            Spacer::min(8.0),
                            // Conditional: show history or placeholder
                            If::new(
                                !history_entries.is_empty(),
                                // History list
                                ForEach::new(
                                    history_entries
                                        .iter()
                                        .rev()
                                        .take(5)
                                        .cloned()
                                        .enumerate()
                                        .collect::<Vec<_>>(),
                                    |(i, _)| *i,
                                    |(_, entry)| {
                                        TextView::new(entry.clone())
                                            .font_size(12.0)
                                            .color(Color::rgb(0x6c, 0x70, 0x86))
                                    },
                                ),
                                // Placeholder
                                TextView::new("No history yet")
                                    .font_size(12.0)
                                    .color(Color::rgb(0x6c, 0x70, 0x86)),
                            ),
                        ))
                        .spacing(4.0)
                        .padding(24.0),
                    ))
                })
            }
        })
        .open_initial_window(WindowOpenRequest::new(
            "counter",
            WindowOptions::new("Counter Widget").size(400, 500),
        ))
        .run();
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_counter_theme_default() {
        let theme = CounterTheme::default();
        assert_ne!(theme.background, Color::BLACK);
        assert_ne!(theme.accent, Color::BLACK);
    }

    #[test]
    fn test_observable_new() {
        // Observable::new() creates shared state
        let counter = Observable::new(0i32);
        assert_eq!(counter.peek(), 0);
        assert!(!counter.is_bound()); // No reactive scope has read it yet.
    }

    #[test]
    fn test_observable_set_and_peek() {
        let counter = Observable::new(0i32);

        counter.set(42);
        assert_eq!(counter.peek(), 42);

        counter.set(counter.peek() + 1);
        assert_eq!(counter.peek(), 43);
    }

    #[test]
    fn test_observable_update() {
        let history = Observable::new(Vec::<String>::new());
        assert!(history.peek().is_empty());

        history.update(|h| h.push("Test entry".to_string()));

        assert_eq!(history.peek().len(), 1);
        assert_eq!(history.peek()[0], "Test entry");
    }

    #[test]
    fn test_history_limit() {
        let history = Observable::new(Vec::<String>::new());

        // Add 7 entries with limit of 5
        for i in 0..7 {
            history.update(|h| {
                h.push(format!("Entry {}", i));
                if h.len() > 5 {
                    h.remove(0);
                }
            });
        }

        // Should only have last 5
        let h = history.peek();
        assert_eq!(h.len(), 5);
        assert_eq!(h[0], "Entry 2");
        assert_eq!(h[4], "Entry 6");
    }

    #[test]
    fn test_observable_clone() {
        let counter = Observable::new(0i32);
        let counter2 = counter.clone();

        counter.set(42);
        assert_eq!(counter2.peek(), 42); // Both point to same data
    }
}
