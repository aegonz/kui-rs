# widget-clock

A small reference widget that shows the current time in a configurable
timezone. Lives under `examples/` because it is a worked example of the
"async-data-driven widget" pattern, not a piece of the framework's public API.

## What this example demonstrates

- **`Observable<String>`** — the formatted time string is held in an
  `Observable`. The view re-reads it each frame; the background task pushes
  updates from a different thread.
- **`MountContext::spawn_cancellable_with_token`** — the per-second update loop
  is spawned at mount time and cancelled in `on_unmount`. The loop selects on
  the token so it can stop immediately instead of waiting for the next timer
  tick.
- **`MountContext::redraw` / `RedrawSignal::notify`** — the mounted task clones
  `ctx.redraw()`, then calls `notify()` after every state push so the view
  rebuilds without polling or awaiting a channel send.
- **Bundled Jiff timezone resolution and formatting** — named zones are
  resolved through `TimeZoneDatabase::bundled`, and `format_time_at` converts
  each `Timestamp` into the configured `TimeZone` before applying a Jiff
  `strtime` pattern.
- **Fallible construction** — `ClockWidget::new` and
  `ClockWidget::default_clock` return `Result`. Construction performs the
  initial format, and the default constructor also resolves
  `America/New_York`, so lookup or format errors surface before mounting.
- **Bounds-driven sizing** — `on_bounds_changed` recomputes the font size
  from the available rect, clamped between `min_font_size` and
  `max_font_size`. Useful as a starting point for any widget whose visual
  output should adapt to the size class given by the layout pass.

## Use it as a template

If you are writing a widget with an external data source (clock, ticker
feed, websocket stream), copy this crate, replace the `format_time_at` call
with your data source, and keep the lifecycle shape:

```text
on_mount        -> spawn token-aware async task that writes Observable
on_unmount      -> cancel task
on_bounds_changed -> recompute layout-dependent visual params
view            -> render from the Observable's current snapshot
```

## Why it is not a workspace library

The crate exposes `ClockWidget` as a public type so it can be embedded in a
binary, but it is not part of the kui surface area: dropping it does not
break the framework, and replacing it with your own implementation is the
expected path. Keeping it under `examples/` makes that contract clear.
