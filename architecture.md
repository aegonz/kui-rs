# KUI Architecture

KUI applications flow from app state to `View`, then to long-lived `Element`
instances, and finally to render `Primitive`s.

## Mental Model

`View` values are cheap declarations. `Element` values are the retained backing
objects that own layout caches, focus behavior, interaction state, and render
behavior. Reconciliation compares a fresh view tree with the retained element
tree and rebuilds only the parts that are dirty or structurally changed.

## Module Map

Use `component` for views, elements, modifiers, layout containers, and primitive
controls. Use `state` and `reactive` for local bindings, app-shared observables,
and dirty tracking. Use `view_host` for the root `ViewContainer`, plugin widget
registry, and message bus. Use `overlay` for modal, popup, tooltip, context menu,
and toast trees owned outside the main view tree.

## Events

The view host receives `InputEvent`s, updates window/focus/capture state, routes
blocking overlays before the main tree, then dispatches through capture, target,
and bubble phases. Gesture recognition classifies pointer input into tap, press,
and drag gestures before interested elements receive `Element::on_gesture`.

## Reconciliation

Dirty state starts in `Observable`, `Signal`, or `Binding` mutation and is
recorded in `DirtyRegistry`. `ViewContainer::rebuild` drains that registry and
supplies all reactive roots, including overlay roots, to the reconciler. Elements
with clean dirty flags skip rebuild through the cached descendant-dirty bit.

## Focus And Interaction

`interaction` tracks window focus, element focus, hover, cursor, and pointer
capture. `FocusManager` owns focus paths and tab traversal. Gesture recognizers
only classify input; they do not own focus or capture.

`kui::current_window()` and `kui::focused_element_globally()` expose a small
process-wide snapshot for app code that needs cross-window focus awareness.
Per-window focus still lives in each `ViewContainer`; the global helpers only
mirror the OS-focused window and its current element target.

## Rendering

The GPU renderer emits one ordered vertex/index stream and splits draw calls only
when the scissor rect changes. The unified atlas is RGBA: solid geometry samples
a white pixel, monochrome glyphs store white texels with alpha coverage, and
color emoji keep source RGBA pixels.

Damage tracking currently stores a single repaint rect per window. Resize,
layout, and tree changes mark the full window; otherwise the damage rect is
intersected with renderer scissor batches before drawing.

## Runtime Robustness

App, command, and per-window event queues use bounded non-blocking channels with
coalescing for replaceable high-frequency events. AccessKit adapters are owned
per window; tree updates are sent from the window task back to the winit thread,
and AccessKit actions re-enter the normal view-host event path.
