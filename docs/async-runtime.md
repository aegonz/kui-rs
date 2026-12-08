# Async Runtime and App Services

KUI owns one Tokio runtime for the app. Consumers should borrow that runtime
through `RuntimeContext` instead of starting a second runtime.

The boundary is:

- KUI owns runtime creation, shutdown cancellation, redraw hooks, and task
  supervision.
- The app owns protocol clients and domain services: HTTP, WebSocket, MQTT,
  gRPC, auth, sensor feeds, persistence, and compute services.

Window frame loops do not run on this runtime. Each window's loop runs on a UI
thread of its own (`kui-ui-<window id>`) that enters the runtime, so a view can
still `tokio::spawn` or read `Handle::current()`; the loop itself never awaits,
and an app task never delays a frame by holding a worker.

A panic on a window's UI thread closes that window and KUI does not restart it:
the app keeps its other windows, and a build with `panic = "abort"` aborts
instead. Each UI thread is named `kui-ui-<window id>`, so Instruments, `sample`
and puffin attribute its time to its window.

## An app with its own runtime

An app that already runs a tokio runtime hands it to KUI instead of letting KUI
build a second one: under a multi-thread `#[tokio::main]`, call
`App::new().with_tokio_handle(tokio::runtime::Handle::current())` before
`run()`. KUI's tasks and every `RuntimeContext` then use the app's runtime. At
exit KUI drains its own supervised tasks and never stops the app's runtime. A
current-thread runtime is refused, and so is `App::run` inside a tokio runtime
without `with_tokio_handle`; both panic with a message that says why. The
runtime needs its time driver (`#[tokio::main]` and `Builder::enable_all` turn
it on), because KUI's exit waits on a tokio timer.

## App-wide services

Create long-lived services with `App::env_with_runtime_context`. The service
should spawn a named supervised task, expose channels or observable state to the
UI, and select on the shutdown token.

```rust
use kui::{App, CancellationToken, RuntimeContext};
use kui::state::Observable;
use tokio::sync::mpsc;

#[derive(Clone)]
struct Reading {
    sensor: String,
    value: f64,
}

enum SensorCommand {
    Subscribe(String),
    Unsubscribe(String),
}

#[derive(Clone)]
struct SensorService {
    commands: mpsc::Sender<SensorCommand>,
    latest_reading: Observable<Option<Reading>>,
}

impl SensorService {
    fn new(runtime: &RuntimeContext) -> Self {
        let (commands, command_rx) = mpsc::channel(128);
        let latest_reading = Observable::new(None);

        runtime.spawn_supervised("sensors", {
            let latest_reading = latest_reading.clone();
            move |shutdown| async move {
                run_sensor_loop(shutdown, command_rx, latest_reading).await
            }
        });

        Self {
            commands,
            latest_reading,
        }
    }
}

async fn run_sensor_loop(
    shutdown: CancellationToken,
    mut commands: mpsc::Receiver<SensorCommand>,
    latest_reading: Observable<Option<Reading>>,
) -> Result<(), String> {
    // Replace this placeholder with a WebSocket, MQTT, or gRPC streaming
    // client owned by the app.
    let mut reconnect_delay = tokio::time::interval(std::time::Duration::from_secs(1));

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => {
                // Send close frames, drain pending messages, or finish gRPC
                // stream shutdown here.
                return Ok(());
            }
            Some(command) = commands.recv() => {
                match command {
                    SensorCommand::Subscribe(sensor) => {
                        // Forward to the open connection.
                        let _ = sensor;
                    }
                    SensorCommand::Unsubscribe(sensor) => {
                        let _ = sensor;
                    }
                }
            }
            _ = reconnect_delay.tick() => {
                latest_reading.set(Some(Reading {
                    sensor: "boiler-1".to_string(),
                    value: 21.5,
                }));
            }
        }
    }
}

fn main() {
    App::new()
        .env_with_runtime_context(SensorService::new)
        .run();
}
```

## Request-response work

Use `RuntimeContext::spawn_logged` for one-shot background work when the caller
does not need a `JoinHandle` but failures must be logged and included in
shutdown reporting.

```rust
runtime.spawn_logged("load-account", async move {
    // Run an HTTP request, update app state, then return.
    //
    // client.get(url).send().await.map_err(|error| error.to_string())?;
    Ok::<(), String>(())
});
```

If the caller needs the result directly, use `RuntimeContext::spawn` and await
the returned Tokio `JoinHandle`.

## Long-lived connections

Use `RuntimeContext::spawn_supervised` for connection managers. The task
receives a child cancellation token linked to app shutdown. This works for:

- WebSocket read/write loops
- MQTT clients
- gRPC streaming clients
- reconnect loops with backoff
- background auth refresh workers

The task should own the connection and communicate with UI state through
channels, `Observable`, or an app-owned store. Do not put protocol-specific
connection abstractions in KUI.

## Shutdown reporting

Every task spawned with `spawn_logged`, `spawn_supervised`, or
`spawn_blocking_logged` is tracked by the runtime task group. On app shutdown,
KUI cancels the app shutdown token, drains the task group, logs task failures,
and reports tasks that miss the shutdown timeout.

Use `RuntimeContext::task_group()` only when you need low-level inspection or
manual cancellation. Most app code should use the higher-level spawn helpers.

## CPU-heavy work

Do not run CPU-heavy or blocking work directly on async worker threads.

For bounded blocking work, use `RuntimeContext::spawn_blocking`:

```rust
let handle = runtime.spawn_blocking(move || {
    build_index(input)
});
```

For fire-and-forget blocking work that returns `Result<(), E>`, use
`spawn_blocking_logged`:

```rust
runtime.spawn_blocking_logged("build-search-index", move || {
    build_search_index(input).map_err(|error| error.to_string())
});
```

Tokio cannot stop a blocking closure after it has started. For sustained CPU
pipelines, use an app-owned compute service with bounded channels, explicit
backpressure, and cooperative cancellation checks inside the work loop.
