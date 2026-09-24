# Overlay Propagation

KUI overlays live inside the unified reconciler tree. There is no
separate router or manager: `OverlayLayerElement` owns every overlay's
element subtree and the lifecycle metadata, the spatial index walks the
host tree topmost-first, and routing flows through the same `ViewContainer`
event pipeline that handles the user view.

## Tree topology

```
OverlayHostElement                            (synthetic root wrapper)
  ├── child[0]: user_view_element             (the user's view subtree)
  └── child[1]: OverlayLayerElement           (full window, painted on top)
                ├── BarrierElement_0          (modal scrim, full-window)
                ├── modal_0_content           (centered)
                ├── popup_0_content           (anchored)
                └── tooltip_0_content         (anchored)
```

`OverlayLayerElement` holds:

- `children: Vec<ElementNode>` — barrier and content subtrees in z-order. Each
  entry with `BarrierBehavior::Modal` installs a sibling `BarrierElement`
  immediately before its content, independent of presentation geometry.
- `entries: Vec<LayerEntry>` — per-overlay metadata: id, presentation kind,
  typed barrier and focus-scope policies, child indices, geometry, dismiss
  policies, and transition state.
- `popup_gap: f32`, `window_size: Size` — layout knobs.

Lifecycle methods on the layer: `show_with_options`,
`update_overlay`, `dismiss` / `dismiss_with_transaction`,
`prune_completed_removals`, `layout_overlays`, `set_window_size`,
`take_dismiss_batches` / `has_dismiss_request`, plus storage helpers
(`element_for[_mut]`, `barrier_for_mut`, `sync_barrier`,
`replace_element`).

## Hit testing and routing

Pointer events route through the `ViewContainer` dispatch shell in
strict order:

1. **Window focus / hover lifecycle** — `WindowFocusGained/Lost`,
   `PointerEntered/Left` update the window-focus and hover caches and may
   release pointer capture.
2. **Keyboard gating** — keyboard events drop on the floor while the
   window isn't focused.
3. **Overlay Escape policy** — the topmost active route alone decides whether
   a non-repeat Esc requests dismissal or continues to focused routing.
4. **Command resolution** — application, window, scene, and focused
   commands resolve through the command layer before raw keyboard input.
5. **Tab traversal** — `handle_tab_traversal` consults the unified
   focus chain (built by `collect_focus_targets`). The chain honors
   `FocusBehavior::ScopeRoot`: when a barrier is encountered, every
   target collected before it is dropped, so Tab cannot leak from a
   modal back into the user view.
6. **Keyboard routing to focused element** — `route_keyboard_to_focused`
   uses the unified `cached_focus_path` regardless of whether the
   focused element lives in the user view or an overlay subtree.
7. **Gesture arena** — recognized gestures (Tap, Press, Drag,
   LongPress) are routed to the gesture target via
   `on_gesture`. Raw pointer events still flow if the gesture didn't
   handle them (most elements default `on_gesture` to `Ignored`).
8. **Pointer capture** — when a previous event requested capture, subsequent
   pointer events resolve that `ElementId` to its current verified path.
9. **MouseMoved** — `handle_mouse_moved` hit-tests the unified spatial
   index, drives the shared `HoverTracker` to synthesize
   `MouseLeft`/`PointerEntered`, and dispatches the move to the hovered
   element.
10. **Other positional events** — the unified hit-test selects a verified
   identity/path, focus updates if appropriate, and three-phase dispatch runs
   capture → target → bubble over that path.

Pointer blocking is enforced by `BarrierElement`, selected through the typed
barrier policy rather than inferred from `OverlayKind`. The barrier:

- Is full-window sized by the overlay layout pass.
- Reports `element_id`, so the unified spatial index includes it as a
  hit candidate.
- Returns `EventOutcome::handled()` for every positional event, so the
  user view never sees a click that misses the modal content.
- Returns `CursorStyle::Default` from `cursor_style_at`, so the OS
  cursor over the backdrop is the standard arrow.
- Reports `FocusBehavior::ScopeRoot`, so Tab traversal scopes inside
  the modal subtree.
- Owns the press-release state machine for backdrop dismiss
  (`press_started` → `dismiss_requested`). When the modal content
  receives a click, the router calls `barrier.cancel_press()` so a
  drag-into-content release does not mis-fire the dismiss.

## Render flow

`ViewContainer::render` calls `reconciler.root().render()`, which
descends into the host. The host renders the user view first, then the
layer; the layer paints each entry's barrier (if any) before its
content. There is no parallel render loop on `ViewContainer` — adding
one would double-paint overlay subtrees.

## Hover synthesis

The shared `interaction::HoverTracker` covers the entire unified tree.
When the topmost interactive element under the cursor changes, the
previously hovered element receives `MouseLeft` and the new one
receives `PointerEntered`. Successive `MouseMoved` events that resolve to
the same element do not re-fire `PointerEntered`. When the cursor leaves
the host (window) or the host loses focus, the cached hover target
receives a synthesized `MouseLeft` so its visual state clears even
though it never sees the cursor crossing the bounds.

Adding a new pointer-event router (or refactoring the existing one)
means: keep the tracker, do not roll a parallel cache. Behaviour-level
tests live in
`crates/kui/src/view_host/container/tests/hover_contract.rs`.

## Backdrop dismissal

A blocking overlay requests dismiss only when the pointer press starts
on the barrier and the release also lands on the barrier. The barrier's
`dismiss_requested` flag is drained as a one-entry causal batch by
`OverlayLayerElement::take_dismiss_batches`, which
`process_overlay_dismiss_requests` runs after every input event.

When a press resolves to modal *content* (not the barrier), the router
calls `OverlayLayerElement::cancel_barrier_press_for_content_child`
which clears the barrier's `press_started` flag. Without this, a press
on the backdrop followed by a drag-into-content release would leave a
stale flag and a later release on the barrier would misfire.

`update_overlay -> sync_barrier` mutates an existing mounted
`BarrierElement` **in place** when only its configuration changes. It
never mounts a throwaway replacement and never `mem::replace`s the live
barrier. Replacing would wipe `press_started`, `dismiss_requested`, and
the exit-transition `progress`; production rebuilds happen mid-click
constantly (async observables, focus changes), so a replace there used
to silently eat the user's click and produce the symptom "click twice
to dismiss". A presentation change that genuinely adds, removes, or
replaces a barrier uses the reconciler lifecycle path so each mounted
subtree receives exactly one teardown.

## Esc-to-dismiss

`ViewContainer::handle_overlay_escape` runs *before* Tab traversal and focused
keyboard routing. On a non-repeat Esc press it asks the layer exactly once for
`request_dismiss_topmost_escape()`. The topmost active entry is authoritative
regardless of whether its typed barrier is modal, light-dismiss, or absent. If
that entry opts out, Esc routes normally to focused content and
never punches through to a lower route. If it accepts, the request enters the
same dismissal-batch drain that fires the route's callback.

## Light-dismiss chains and veto

One outside press may select a top-to-bottom chain of transient surfaces. The
layer preserves that causal relationship as a single batch rather than a flat
set of IDs. `process_overlay_dismiss_requests` consults each route's
`on_pop_attempt` from top to bottom; a veto keeps that route and every lower
ancestor in the same batch mounted. Independent Esc or barrier requests are
separate batches, so a veto cannot suppress unrelated work.

## Animation

`BarrierElement` owns one persistent `AnimationController`, a retargetable
`Tween<f32>`, and a paint-only subscription. It fades from `1.0` to `0.0`
when `OverlayLayerElement::dismiss_with_transaction` calls
`barrier.begin_exit(transaction, now)` alongside the content's
`begin_removal_transition`. The layer keeps the entry mounted until
**both** `removal_transition_complete` and `BarrierElement::exit_complete`
return true, so the scrim never disappears a frame before the content
nor lingers afterwards. `AnimatedOpacity::begin_removal_transition`
animates the content back toward its latest configured `initial_opacity`
with the same complete `AnimationSpec`, preserving sequences, keyframes,
repetition, delays, and physics across entry and exit.

Non-blocking overlays (popups and tooltips) store their content
behind a `ScrollBoundaryElement` wrapper. `begin_removal_transition` and
`removal_transition_complete` are dispatched directly to that stored
element and are not auto-recursed, so the boundary implements `Lifecycle`
to forward them to its child. A non-blocking popup whose content uses
`.animated_opacity(...)` therefore plays the same fade-out on dismiss as a
modal — the wrapper is transparent to the exit transition.

## Focus save / restore / auto-focus

Every mounted route appends an ordered focus frame. An isolated route records a
restoring opener **before** auto-focusing its first focusable element; an
inherited route starts as a non-restoring frame. Geometry and pointer blocking
do not imply focus save/restore ownership. Ordered frames preserve the logical
opener chain across middle removals and policy transitions. Isolated upper
routes always defer a lower restore. Inherited upper routes do so only while
their content owns focus, and then carry that restore obligation until their
own removal while focus remains inside them; if focus leaves, the debt is
cancelled rather than stealing the new external target. Unfocused inherited
routes do not suppress restoration. A route
changing from isolated to inherited clears its own snapshot while retaining
any lower restore obligation already transferred to it.
Both explicit dismiss requests and declarative stale-key removal call
`restore_focus_for_overlay` **before** `dismiss_with_transaction` and the
user's `on_dismiss` callback, so the callback observes a valid pre-overlay
focus state. Defensive cleanup for a layer entry that disappeared outside a
semantic dismiss drains bookkeeping without synthesizing the callback. Stale
paths (a rebuild dropped the saved element) are handled by re-resolving the
saved element id through `path_for_id`; if the element is gone, focus is
cleared instead.

## Dirty marking

Overlay subtrees live inside the reconciler root, so exact reactive dirty marks
reach their retained overlay owners through the normal dirty-path index. A
genuine global-description invalidation uses
`Reconciler::force_full_tree_reconcile`; there is no separate overlay
dirty-marking hook or `ReactiveRoot` pass.
