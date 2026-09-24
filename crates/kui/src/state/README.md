# KUI State Decision Guide

Use the smallest state type that matches who owns the value and where it must be
read.

## `Signal<T>` plus `StateRef`

Use this for low-level element-local state. `BuildContext::element_state`
returns a copyable `Signal<T>` handle and the current value for the build pass.
Capture the signal and a `StateRef` in event handlers when the handler needs to
mutate that state.

Nonzero `slot` values are stable keys. Slot `0` is positional and should only be
used when the factory's state calls are unconditional and in a fixed order. Use
`element_state_keyed(key, init)` for conditional state.

State initializers are lazy per resolved cell. For a vacant cell, KUI invokes
the initializer synchronously with no `StateStorage` guard held; an existing
cell skips it and returns its current value. Concurrent creators for the same
identity are unsupported. If they occur, more than one initializer may run,
but the first committed value wins and every losing creator receives that
stored value.

## `Binding<T>`

Use this when a parent owns a value but a child must read and write it directly.
Create scope-owned bindings with `ReactiveContext::state`. Creating a binding
does not subscribe the scope; call `ctx.read(&binding)` where its current value
changes the description. Children that consume the binding directly own their
own exact dependency lease.

`ReactiveContext::state` and `state_keyed` use the same lazy, synchronous,
guard-free initializer contract described above.

`Binding::get()` returns `Option<T>` because the owning element may have
unmounted while a binding handle is still alive. Use `unwrap_get()` only in
tests or framework internals where a mounted-owner invariant is explicit.

## `Observable<T>`

Use this for app-shared state, async tasks, or cross-thread producers. Read it
with `ReactiveContext::read` inside the narrowest correct `Reactive::scope`.
Mutations mark only exact subscribers dirty and request a redraw through their
owning window runtime.

## `StateRef`

Use `StateRef` as the closure-safe access path for an existing `Signal<T>`. It
does not own state by itself; it is a handle to the storage and redraw channel
for the current host.
