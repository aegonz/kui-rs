//! Focus rings (pointer vs keyboard) and scene-switch focus replacement.

use super::*;

#[test]
fn pointer_focused_button_does_not_render_focus_ring() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Click")));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 12.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 12.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });

    assert!(container.interaction_state().focused().is_some());
    assert!(
        rects_with_stroke(
            container.render(),
            Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 2.0)
        )
        .is_empty()
    );
}

#[test]
fn keyboard_focused_button_renders_focus_ring() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Click")));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));

    assert!(container.interaction_state().focused().is_some());
    assert_eq!(
        rects_with_stroke(
            container.render(),
            Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 2.0)
        )
        .len(),
        1
    );
}

#[test]
fn scene_switch_restores_focus_to_replacement_focusable() {
    let (handle, tx) = test_runtime_and_channel();
    let scene = Observable::new(TestScene::Login);
    let scene_for_view = scene.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let current_scene = ctx.read(&scene_for_view);
                let current_scene_id = match current_scene {
                    TestScene::Login => "login",
                    TestScene::Workspace => "workspace",
                };
                Box::new(SceneSwitch::new(current_scene_id, |scene| match scene {
                    scene if scene.as_str() == "login" => {
                        Box::new(Button::text("Login")) as Box<dyn AnyView>
                    }
                    _ => Box::new(Button::text("Workspace")) as Box<dyn AnyView>,
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 12.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 12.0,
        y: 12.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    });
    let initial_focus = container.interaction_state().focused();
    assert!(initial_focus.is_some());

    scene.set(TestScene::Workspace);
    container.rebuild();
    container.layout();

    // Phase 4 focus-restoration policy: when the focused element is
    // removed, focus moves to the nearest surviving sibling in tab order
    // (here, the replacement Workspace button at the same path) rather
    // than disappearing entirely.
    let restored = container
        .focus_manager()
        .focused()
        .cloned()
        .expect("focus restoration installs a new target");
    assert_ne!(Some(restored.element_id), initial_focus);
}

#[test]
// Focus-replacement scenario with a custom FocusProbeView impl plus a
// sequenced rebuild/focus/notify check; splitting would scatter the
// single regression case across helpers.
#[allow(clippy::too_many_lines)]
fn stale_focus_path_does_not_notify_replacement_element() {
    struct FocusProbeView {
        id: ElementId,
        focus_lost_count: Arc<AtomicUsize>,
    }

    struct FocusProbeElement {
        id: ElementId,
        focus_lost_count: Arc<AtomicUsize>,
    }

    impl View for FocusProbeView {
        type Element = FocusProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            FocusProbeElement {
                id: self.id,
                focus_lost_count: self.focus_lost_count.clone(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.id != self.id;
            element.id = self.id;
            element.focus_lost_count = self.focus_lost_count.clone();
            changed
        }
    }

    impl Element for FocusProbeElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::new(120.0, 32.0)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_event_handler(&self) -> Option<&dyn EventHandler> {
            Some(self)
        }

        fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn participates_in_hit_testing(&self) -> bool {
            true
        }

        fn as_focusable(&self) -> Option<&dyn Focusable> {
            Some(self)
        }

        fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
            Some(self)
        }
    }
    impl EventHandler for FocusProbeElement {
        fn on_event(
            &mut self,
            event: &InputEvent,
            _ctx: &EventContext,
            _bounds: Rect,
        ) -> EventOutcome {
            if matches!(event, InputEvent::FocusLost { .. }) {
                self.focus_lost_count.fetch_add(1, Ordering::SeqCst);
            }
            EventOutcome::ignored()
        }
    }

    impl Focusable for FocusProbeElement {
        fn focus_behavior(&self) -> FocusBehavior {
            FocusBehavior::focusable()
        }
    }

    let (handle, tx) = test_runtime_and_channel();
    let first_id = ElementId::new();
    let replacement_id = ElementId::new();
    let revision = Observable::new(0usize);
    let revision_for_view = revision.clone();
    let focus_lost_count = Arc::new(AtomicUsize::new(0));
    let focus_lost_for_view = focus_lost_count.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let id = if ctx.read(&revision_for_view) == 0 {
                    first_id
                } else {
                    replacement_id
                };
                Box::new(FocusProbeView {
                    id,
                    focus_lost_count: focus_lost_for_view.clone(),
                })
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(200.0, 80.0));
    container.rebuild();
    container.layout();

    click_left(&mut container, 8.0, 8.0);
    assert_eq!(container.interaction_state().focused(), Some(first_id));

    revision.set(1);
    container.rebuild();
    container.layout();

    assert_eq!(
        focus_lost_count.load(Ordering::SeqCst),
        0,
        "replacement elements must not receive stale FocusLost events for removed focused ids"
    );
    // Phase 4 restoration: focus moves to the surviving sibling (the
    // replacement element at the same path), not to None.
    let focused = container.focus_manager().focused().cloned();
    assert!(focused.is_some());
    assert_ne!(focused.map(|f| f.element_id), Some(first_id));
}

#[test]
fn scene_switch_scene_change_releases_removed_capture() {
    let (handle, tx) = test_runtime_and_channel();
    let scene = Observable::new(TestScene::Login);
    let scene_for_view = scene.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let current_scene = ctx.read(&scene_for_view);
                let current_scene_id = match current_scene {
                    TestScene::Login => "login",
                    TestScene::Workspace => "workspace",
                };
                Box::new(SceneSwitch::new(current_scene_id, |scene| match scene {
                    scene if scene.as_str() == "login" => {
                        Box::new(Reactive::scope(|scene_ctx: &mut ReactiveContext<'_>| {
                            let value = scene_ctx.state(0, || "abcd".to_string());
                            TextField::new(value).frame_size(160.0, 34.0)
                        })) as Box<dyn AnyView>
                    }
                    _ => Box::new(Button::text("Workspace")) as Box<dyn AnyView>,
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(240.0, 100.0));
    container.rebuild();
    container.layout();
    let style = TextFieldStyle::default();
    assert!(container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: style.padding.left + 1.0,
        y: 17.0,
        modifiers: crate::input::Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }));
    assert!(container.interaction_state().captured().is_some());

    scene.set(TestScene::Workspace);
    container.rebuild();
    container.layout();

    assert!(container.interaction_state().captured().is_none());
}
