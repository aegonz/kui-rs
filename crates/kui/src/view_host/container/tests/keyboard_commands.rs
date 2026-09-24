use super::*;
use crate::input::{Command, CommandBinding, CommandDescriptor, CommandState, Shortcut};
use crate::scene::SceneId;

fn command_shortcut() -> Shortcut {
    Shortcut::logical(Key::Character('k'), Modifiers::primary_shortcut())
}

fn key_l_shortcut() -> Shortcut {
    Shortcut::logical(Key::Character('l'), Modifiers::primary_shortcut())
}

fn key_k_event() -> InputEvent {
    keyboard_key_event(
        Key::Character('k'),
        PhysicalKey::Code(PhysicalKeyCode::KeyK),
        Modifiers::primary_shortcut(),
    )
}

fn key_l_event() -> InputEvent {
    keyboard_key_event(
        Key::Character('l'),
        PhysicalKey::Code(PhysicalKeyCode::KeyL),
        Modifiers::primary_shortcut(),
    )
}

fn escape_event() -> InputEvent {
    keyboard_key_event(
        Key::Named(NamedKey::Escape),
        PhysicalKey::Code(PhysicalKeyCode::Escape),
        Modifiers::empty(),
    )
}

#[test]
fn application_keyboard_shortcut_runs_without_focused_element() {
    let (handle, tx) = test_runtime_and_channel();
    let called = Arc::new(AtomicBool::new(false));
    let called_for_view = called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let called = called_for_view.clone();
        Box::new(TextView::new("Root").application_keyboard_shortcut(
            "app.command_palette",
            command_shortcut(),
            move || called.store(true, Ordering::SeqCst),
        ))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(called.load(Ordering::SeqCst));
}

/// Diagnostics must *explain* why a command is unavailable, not merely omit it.
///
/// A validator-disabled command is the case that cost a full audit to diagnose:
/// it matches nothing and is indistinguishable from "no such shortcut exists".
/// `CommandSnapshot` cannot answer it — a hidden command is simply absent, so
/// absence has three possible meanings. Diagnostics separate them.
#[test]
fn command_diagnostics_report_why_each_candidate_is_unavailable() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            TextView::new("Root")
                .keyboard_command_descriptor(
                    CommandDescriptor::new("app.disabled", "Disabled command")
                        .shortcut(command_shortcut())
                        .application(),
                    || {},
                )
                .validate_with(|_, state| state.disabled())
                .keyboard_command_descriptor(
                    CommandDescriptor::new("app.live", "Live command")
                        .shortcut(key_l_shortcut())
                        .application(),
                    || {},
                ),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let diagnostics = container.command_diagnostics();

    let disabled = diagnostics
        .iter()
        .find(|entry| entry.descriptor.command.id() == "app.disabled")
        .expect("a disabled command must still be listed, with a reason");
    assert!(!disabled.enabled, "the validator is the reason");
    assert!(disabled.scope_admitted, "scope is not the reason");
    assert!(!disabled.modal_blocked, "no modal is mounted");

    let live = diagnostics
        .iter()
        .find(|entry| entry.descriptor.command.id() == "app.live")
        .expect("a live command must be listed too");
    assert!(live.enabled);
    assert!(live.scope_admitted);
    assert!(!live.modal_blocked);
}

/// A focused text input owns its editing keys against a wider ancestor command.
///
/// Commands resolve before raw focused delivery, which is inverted relative to
/// DOM, AppKit, and Compose. That is invisible while every command is
/// `CommandScope::Focused` (a focused field is off the provider's path, so
/// nothing competes) and destructive the moment one widens: an ancestor's
/// `Home`/arrow binding silently steals caret navigation out of the field the
/// user is typing in.
#[test]
fn focused_text_input_keeps_editing_keys_against_a_window_scoped_command() {
    let (handle, tx) = test_runtime_and_channel();
    let stolen = Arc::new(AtomicBool::new(false));
    let stolen_for_view = stolen.clone();
    let value_binding: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let binding_for_view = value_binding.clone();

    let view_factory: ViewFactory = Box::new(move || {
        let stolen = stolen_for_view.clone();
        let binding_for_view = binding_for_view.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let stolen = stolen.clone();
            DynView::new({
                let value = ctx.state(0, || "ab".to_owned());
                *binding_for_view.lock() = Some(value.clone());
                Box::new(
                    TextField::new(value)
                        .placeholder("Field")
                        .auto_focus(true)
                        .window_keyboard_shortcut(
                            "app.steals_home",
                            Shortcut::logical(Key::Named(NamedKey::Home), Modifiers::empty()),
                            move || stolen.store(true, Ordering::SeqCst),
                        ),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(
        container.focused_element_accepts_text_input(),
        "fixture must auto-focus the field"
    );

    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Home),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));
    container.handle_input(keyboard_text_event("z"));

    assert!(
        !stolen.load(Ordering::SeqCst),
        "the window-scoped Home command must not steal caret navigation"
    );
    assert_eq!(
        value_binding
            .lock()
            .as_ref()
            .expect("binding captured")
            .unwrap_get(),
        "zab",
        "Home must reach the field, putting the caret before 'ab'"
    );
}

#[test]
fn command_snapshot_includes_disabled_visible_descriptor_and_hides_hidden_commands() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            TextView::new("Root")
                .keyboard_command_descriptor(
                    CommandDescriptor::new("app.disabled", "Disabled command")
                        .shortcut(command_shortcut())
                        .application(),
                    || {},
                )
                .validate_with(|_, state| state.disabled())
                .keyboard_command_descriptor(
                    CommandDescriptor::new("app.hidden", "Hidden command")
                        .shortcut(key_l_shortcut())
                        .application(),
                    || {},
                )
                .validate_with(|_, _| CommandState::HIDDEN),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    let snapshot = container.command_snapshot();

    assert_eq!(snapshot.commands.len(), 1);
    assert_eq!(snapshot.commands[0].command.id(), "app.disabled");
    assert_eq!(snapshot.commands[0].title, "Disabled command");
    assert!(!snapshot.commands[0].state.can_run());
    assert!(!container.handle_input(key_k_event()));
}

#[test]
fn later_exact_application_shortcut_conflict_wins() {
    let (handle, tx) = test_runtime_and_channel();
    let first_called = Arc::new(AtomicBool::new(false));
    let second_called = Arc::new(AtomicBool::new(false));
    let first_for_view = first_called.clone();
    let second_for_view = second_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let first_called = first_for_view.clone();
        let second_called = second_for_view.clone();
        Box::new(VStack::new((
            TextView::new("First").application_keyboard_shortcut(
                "app.first",
                command_shortcut(),
                move || first_called.store(true, Ordering::SeqCst),
            ),
            TextView::new("Second").application_keyboard_shortcut(
                "app.second",
                command_shortcut(),
                move || second_called.store(true, Ordering::SeqCst),
            ),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(!first_called.load(Ordering::SeqCst));
    assert!(second_called.load(Ordering::SeqCst));
}

#[test]
fn keyboard_input_before_first_rebuild_is_ignored() {
    let mut container = test_container();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(!container.handle_input(key_k_event()));
}

#[test]
fn focused_keyboard_shortcut_beats_window_shortcut() {
    let (handle, tx) = test_runtime_and_channel();
    let focused_called = Arc::new(AtomicBool::new(false));
    let window_called = Arc::new(AtomicBool::new(false));
    let focused_for_view = focused_called.clone();
    let window_for_view = window_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let focused_called = focused_for_view.clone();
        let window_called = window_for_view.clone();
        Box::new(
            Button::text("Run")
                .keyboard_shortcut("button.run", command_shortcut(), move || {
                    focused_called.store(true, Ordering::SeqCst);
                })
                .window_keyboard_shortcut("window.run", command_shortcut(), move || {
                    window_called.store(true, Ordering::SeqCst);
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 20.0);

    assert!(container.handle_input(key_k_event()));
    assert!(focused_called.load(Ordering::SeqCst));
    assert!(!window_called.load(Ordering::SeqCst));
}

#[test]
fn window_keyboard_shortcut_beats_application_shortcut() {
    let (handle, tx) = test_runtime_and_channel();
    let window_called = Arc::new(AtomicBool::new(false));
    let application_called = Arc::new(AtomicBool::new(false));
    let window_for_view = window_called.clone();
    let application_for_view = application_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let window_called = window_for_view.clone();
        let application_called = application_for_view.clone();
        Box::new(
            TextView::new("Window")
                .window_keyboard_shortcut("window.run", command_shortcut(), move || {
                    window_called.store(true, Ordering::SeqCst);
                })
                .application_keyboard_shortcut("application.run", command_shortcut(), move || {
                    application_called.store(true, Ordering::SeqCst);
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(window_called.load(Ordering::SeqCst));
    assert!(!application_called.load(Ordering::SeqCst));
}

#[test]
fn scene_keyboard_shortcut_beats_application_shortcut() {
    let (handle, tx) = test_runtime_and_channel();
    let scene_called = Arc::new(AtomicBool::new(false));
    let application_called = Arc::new(AtomicBool::new(false));
    let scene_for_view = scene_called.clone();
    let application_for_view = application_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let scene_called = scene_for_view.clone();
        let application_called = application_for_view.clone();
        Box::new(
            TextView::new("Scene")
                .scene_keyboard_shortcut("scene.run", command_shortcut(), move || {
                    scene_called.store(true, Ordering::SeqCst);
                })
                .application_keyboard_shortcut("application.run", command_shortcut(), move || {
                    application_called.store(true, Ordering::SeqCst);
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(scene_called.load(Ordering::SeqCst));
    assert!(!application_called.load(Ordering::SeqCst));
}

#[test]
fn scene_switch_routes_scene_commands_only_from_active_scene() {
    let (handle, tx) = test_runtime_and_channel();
    let active_scene: Arc<parking_lot::Mutex<Option<Binding<&'static str>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let login_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let workspace_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let scene_for_view = active_scene.clone();
    let login_for_view = login_called.clone();
    let workspace_for_view = workspace_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let login_called = login_for_view.clone();
                let workspace_called = workspace_for_view.clone();
                let scene = ctx.state(0, || "login");
                let active_scene = ctx.read(&scene).expect("scene state remains mounted");
                *scene_for_view.lock() = Some(scene.clone());
                Box::new(SceneSwitch::new(active_scene, move |scene| match scene {
                    scene if scene.as_str() == "login" => {
                        let login_called = login_called.clone();
                        Box::new(TextView::new("Login").scene_keyboard_shortcut(
                            "scene.login",
                            command_shortcut(),
                            move || {
                                login_called.fetch_add(1, Ordering::SeqCst);
                            },
                        ))
                    }
                    _ => {
                        let workspace_called = workspace_called.clone();
                        Box::new(TextView::new("Workspace").scene_keyboard_shortcut(
                            "scene.workspace",
                            command_shortcut(),
                            move || {
                                workspace_called.fetch_add(1, Ordering::SeqCst);
                            },
                        ))
                    }
                }))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert_eq!(login_called.load(Ordering::SeqCst), 1);
    assert_eq!(workspace_called.load(Ordering::SeqCst), 0);

    active_scene
        .lock()
        .as_ref()
        .expect("scene binding should be captured")
        .set("workspace");
    container.rebuild();
    container.layout();

    assert!(container.handle_input(key_k_event()));
    assert_eq!(login_called.load(Ordering::SeqCst), 1);
    assert_eq!(workspace_called.load(Ordering::SeqCst), 1);
}

#[test]
fn focused_scene_scope_beats_inactive_scene_scope() {
    let (handle, tx) = test_runtime_and_channel();
    let left_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let right_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let left_for_view = left_called.clone();
    let right_for_view = right_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let left_called = left_for_view.clone();
        let right_called = right_for_view.clone();
        Box::new(HStack::new((
            SceneScope::new("left", move || {
                let left_called = left_called.clone();
                Box::new(
                    Button::text("Left")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.left", command_shortcut(), move || {
                            left_called.fetch_add(1, Ordering::SeqCst);
                        }),
                )
            }),
            SceneScope::new("right", move || {
                let right_called = right_called.clone();
                Box::new(
                    Button::text("Right")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.right", command_shortcut(), move || {
                            right_called.fetch_add(1, Ordering::SeqCst);
                        }),
                )
            }),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    click_left(&mut container, 20.0, 20.0);
    assert_eq!(
        container.active_scene_id().map(SceneId::as_str),
        Some("left")
    );
    assert!(container.handle_input(key_k_event()));
    assert_eq!(left_called.load(Ordering::SeqCst), 1);
    assert_eq!(right_called.load(Ordering::SeqCst), 0);

    click_left(&mut container, 150.0, 20.0);
    assert_eq!(
        container.active_scene_id().map(SceneId::as_str),
        Some("right")
    );
    assert!(container.handle_input(key_k_event()));
    assert_eq!(left_called.load(Ordering::SeqCst), 1);
    assert_eq!(right_called.load(Ordering::SeqCst), 1);
}

#[test]
fn last_clicked_passive_scene_receives_scene_commands_without_focus() {
    let (handle, tx) = test_runtime_and_channel();
    let left_called = Arc::new(AtomicBool::new(false));
    let right_called = Arc::new(AtomicBool::new(false));
    let left_for_view = left_called.clone();
    let right_for_view = right_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let left_called = left_for_view.clone();
        let right_called = right_for_view.clone();
        Box::new(HStack::new((
            SceneScope::new("left", move || {
                let left_called = left_called.clone();
                Box::new(
                    RectView::filled(Color::rgb(0x22, 0x22, 0x22))
                        .size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.left", command_shortcut(), move || {
                            left_called.store(true, Ordering::SeqCst);
                        }),
                )
            }),
            SceneScope::new("right", move || {
                let right_called = right_called.clone();
                Box::new(
                    RectView::filled(Color::rgb(0x44, 0x44, 0x44))
                        .size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.right", command_shortcut(), move || {
                            right_called.store(true, Ordering::SeqCst);
                        }),
                )
            }),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    click_left(&mut container, 150.0, 20.0);

    assert!(container.interaction_state().focused().is_none());
    assert_eq!(
        container.active_scene_id().map(SceneId::as_str),
        Some("right")
    );
    assert!(container.handle_input(key_k_event()));
    assert!(!left_called.load(Ordering::SeqCst));
    assert!(right_called.load(Ordering::SeqCst));
}

#[test]
fn hover_over_another_scene_does_not_steal_active_scene() {
    let (handle, tx) = test_runtime_and_channel();
    let left_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let right_called = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let left_for_view = left_called.clone();
    let right_for_view = right_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let left_called = left_for_view.clone();
        let right_called = right_for_view.clone();
        Box::new(HStack::new((
            SceneScope::new("left", move || {
                let left_called = left_called.clone();
                Box::new(
                    Button::text("Left")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.left", command_shortcut(), move || {
                            left_called.fetch_add(1, Ordering::SeqCst);
                        }),
                )
            }),
            SceneScope::new("right", move || {
                let right_called = right_called.clone();
                Box::new(
                    Button::text("Right")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.right", command_shortcut(), move || {
                            right_called.fetch_add(1, Ordering::SeqCst);
                        }),
                )
            }),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    click_left(&mut container, 20.0, 20.0);
    container.handle_input(InputEvent::MouseMoved {
        x: 150.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });

    assert_eq!(
        container.active_scene_id().map(SceneId::as_str),
        Some("left")
    );
    assert!(container.handle_input(key_k_event()));
    assert_eq!(left_called.load(Ordering::SeqCst), 1);
    assert_eq!(right_called.load(Ordering::SeqCst), 0);
}

#[test]
fn command_snapshot_omits_inactive_scene_commands() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(HStack::new((
            SceneScope::new("left", || {
                Box::new(
                    Button::text("Left")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.left", command_shortcut(), || {}),
                )
            }),
            SceneScope::new("right", || {
                Box::new(
                    Button::text("Right")
                        .frame_size(120.0, 60.0)
                        .scene_keyboard_shortcut("scene.right", command_shortcut(), || {}),
                )
            }),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 20.0);

    let snapshot = container.command_snapshot();
    let command_ids: Vec<_> = snapshot
        .commands
        .iter()
        .map(|descriptor| descriptor.command.id())
        .collect();

    assert!(command_ids.contains(&"scene.left"));
    assert!(!command_ids.contains(&"scene.right"));
}

#[test]
fn removing_active_scene_clears_scene_context_to_window_root() {
    let (handle, tx) = test_runtime_and_channel();
    let show_right = Observable::new(true);
    let show_right_for_view = show_right.clone();
    let right_called = Arc::new(AtomicBool::new(false));
    let root_called = Arc::new(AtomicBool::new(false));
    let right_for_view = right_called.clone();
    let root_for_view = root_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let show_right = ctx.read(&show_right_for_view);
                let right_called = right_for_view.clone();
                let root_called = root_for_view.clone();
                let left = SceneScope::new("left", || {
                    Box::new(
                        RectView::filled(Color::rgb(0x22, 0x22, 0x22))
                            .size(120.0, 60.0)
                            .scene_keyboard_shortcut("scene.left", command_shortcut(), || {}),
                    )
                });
                if show_right {
                    Box::new(
                        HStack::new((
                            left,
                            SceneScope::new("right", move || {
                                let right_called = right_called.clone();
                                Box::new(
                                    RectView::filled(Color::rgb(0x44, 0x44, 0x44))
                                        .size(120.0, 60.0)
                                        .scene_keyboard_shortcut(
                                            "scene.right",
                                            command_shortcut(),
                                            move || right_called.store(true, Ordering::SeqCst),
                                        ),
                                )
                            }),
                        ))
                        .scene_keyboard_shortcut(
                            "scene.root",
                            command_shortcut(),
                            move || {
                                root_called.store(true, Ordering::SeqCst);
                            },
                        ),
                    ) as Box<dyn AnyView>
                } else {
                    Box::new(left.scene_keyboard_shortcut(
                        "scene.root",
                        command_shortcut(),
                        move || {
                            root_called.store(true, Ordering::SeqCst);
                        },
                    )) as Box<dyn AnyView>
                }
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 120.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    click_left(&mut container, 150.0, 20.0);
    assert_eq!(
        container.active_scene_id().map(SceneId::as_str),
        Some("right")
    );
    assert!(container.handle_input(key_k_event()));
    assert!(right_called.load(Ordering::SeqCst));
    assert!(!root_called.load(Ordering::SeqCst));

    show_right.set(false);
    container.rebuild();
    container.layout();

    assert!(container.active_scene_id().is_none());
    assert!(container.handle_input(key_k_event()));
    assert!(root_called.load(Ordering::SeqCst));
}

#[test]
fn application_commands_are_window_local_to_focused_container() {
    let (first_handle, first_tx) = test_runtime_and_channel();
    let (second_handle, second_tx) = test_runtime_and_channel();
    let first_called = Arc::new(AtomicBool::new(false));
    let second_called = Arc::new(AtomicBool::new(false));
    let first_for_view = first_called.clone();
    let second_for_view = second_called.clone();
    let first_view: ViewFactory = Box::new(move || {
        let first_called = first_for_view.clone();
        Box::new(TextView::new("First").application_keyboard_shortcut(
            "app.first",
            command_shortcut(),
            move || first_called.store(true, Ordering::SeqCst),
        ))
    });
    let second_view: ViewFactory = Box::new(move || {
        let second_called = second_for_view.clone();
        Box::new(TextView::new("Second").application_keyboard_shortcut(
            "app.second",
            command_shortcut(),
            move || second_called.store(true, Ordering::SeqCst),
        ))
    });
    let mut first = ViewContainer::new(first_view, first_handle, first_tx);
    let mut second = ViewContainer::new(second_view, second_handle, second_tx);
    for container in [&mut first, &mut second] {
        container.resize(Size::new(320.0, 120.0));
        container.rebuild();
        container.layout();
        // State the window-focus precondition explicitly rather than relying on
        // the `InteractionState` default: a container accepts keyboard until it
        // is told otherwise, so an unfocused window must be told.
        container.handle_input(InputEvent::WindowFocusLost {
            timestamp: EventTimestamp::now(),
        });
    }

    first.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    assert!(!second.handle_input(key_k_event()));
    assert!(first.handle_input(key_k_event()));
    assert!(first_called.load(Ordering::SeqCst));
    assert!(!second_called.load(Ordering::SeqCst));

    first.handle_input(InputEvent::WindowFocusLost {
        timestamp: EventTimestamp::now(),
    });
    second.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(!first.handle_input(key_k_event()));
    assert!(second.handle_input(key_k_event()));
    assert!(second_called.load(Ordering::SeqCst));
}

#[test]
fn focused_shortcut_off_focus_path_is_ignored() {
    let (handle, tx) = test_runtime_and_channel();
    let focused_called = Arc::new(AtomicBool::new(false));
    let application_called = Arc::new(AtomicBool::new(false));
    let focused_for_view = focused_called.clone();
    let application_for_view = application_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let focused_called = focused_for_view.clone();
        let application_called = application_for_view.clone();
        Box::new(VStack::new((
            Button::text("Other").keyboard_shortcut("other.run", command_shortcut(), move || {
                focused_called.store(true, Ordering::SeqCst);
            }),
            Button::text("Focused").application_keyboard_shortcut(
                "application.run",
                command_shortcut(),
                move || {
                    application_called.store(true, Ordering::SeqCst);
                },
            ),
        )))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 60.0);

    assert!(container.handle_input(key_k_event()));
    assert!(!focused_called.load(Ordering::SeqCst));
    assert!(application_called.load(Ordering::SeqCst));
}

#[test]
fn command_inside_semantic_boundary_is_not_resolved() {
    let (handle, tx) = test_runtime_and_channel();
    let called = Arc::new(AtomicBool::new(false));
    let called_for_view = called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let called = called_for_view.clone();
        Box::new(Button::new(
            TextView::new("Hidden").application_keyboard_shortcut(
                "hidden.run",
                command_shortcut(),
                move || called.store(true, Ordering::SeqCst),
            ),
        ))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(!container.handle_input(key_k_event()));
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn focused_text_field_command_beats_application_same_shortcut() {
    let (handle, tx) = test_runtime_and_channel();
    let application_called = Arc::new(AtomicBool::new(false));
    let application_for_view = application_called.clone();
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let value_for_view = value_slot.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, || "abcd".to_string());
                *value_for_view.lock() = Some(value.clone());
                let application_called = application_for_view.clone();
                Box::new(
                    TextField::new(value)
                        .frame_size(160.0, 34.0)
                        .application_keyboard_shortcut(
                            "app.select_all",
                            Shortcut::physical(
                                PhysicalKey::Code(PhysicalKeyCode::KeyA),
                                Modifiers::primary_shortcut(),
                            ),
                            move || {
                                application_called.store(true, Ordering::SeqCst);
                            },
                        ),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 20.0);

    assert!(container.handle_input(keyboard_key_event(
        Key::Unidentified,
        PhysicalKey::Code(PhysicalKeyCode::KeyA),
        Modifiers::primary_shortcut(),
    )));

    assert!(!application_called.load(Ordering::SeqCst));
    assert_eq!(
        value_slot
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "abcd"
    );
    assert!(
        !rects_with_fill(container.render(), Color::rgba(0x89, 0xb4, 0xfa, 0x66)).is_empty(),
        "focused text field should resolve primary+A to its built-in select-all command"
    );
}

#[test]
fn focus_shortcut_moves_keyboard_focus_to_descendant() {
    let (handle, tx) = test_runtime_and_channel();
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let value_for_view = value_slot.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                *value_for_view.lock() = Some(value.clone());
                Box::new(
                    TextField::new(value)
                        .frame_size(160.0, 34.0)
                        .focus_on_keyboard_command(
                            CommandBinding::new(
                                Command::new("app.focus_search"),
                                command_shortcut(),
                            )
                            .window(),
                        ),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(container.handle_input(keyboard_text_event("n")));
    assert_eq!(
        value_slot
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        "n"
    );
}

#[test]
fn focused_text_field_clear_focus_outcome_unfocuses_container() {
    let (handle, tx) = test_runtime_and_channel();
    let value_slot: Arc<parking_lot::Mutex<Option<Binding<String>>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let value_for_view = value_slot.clone();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                *value_for_view.lock() = Some(value.clone());
                Box::new(
                    TextField::new(value)
                        .clear_or_blur_on_escape()
                        .frame_size(160.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    click_left(&mut container, 20.0, 20.0);

    assert!(container.focused_element().is_some());
    assert!(container.handle_input(escape_event()));
    assert!(container.focused_element().is_none());
    assert!(!container.handle_input(keyboard_text_event("n")));
    assert_eq!(
        value_slot
            .lock()
            .as_ref()
            .expect("binding should be captured")
            .unwrap_get(),
        ""
    );
}

#[test]
fn command_wrapper_extra_binding_invokes_same_action() {
    let (handle, tx) = test_runtime_and_channel();
    let called = Arc::new(AtomicBool::new(false));
    let called_for_view = called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let called = called_for_view.clone();
        Box::new(
            TextView::new("Text")
                .keyboard_command(
                    CommandBinding::new(Command::new("multi.run"), command_shortcut())
                        .application(),
                    move || called.store(true, Ordering::SeqCst),
                )
                .binding(
                    CommandBinding::new(
                        Command::new("multi.run"),
                        Shortcut::logical(Key::Character('l'), Modifiers::primary_shortcut()),
                    )
                    .application(),
                ),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_l_event()));
    assert!(called.load(Ordering::SeqCst));
}

#[test]
fn scene_shortcut_under_blocking_modal_is_suppressed() {
    let (handle, tx) = test_runtime_and_channel();
    let scene_called = Arc::new(AtomicBool::new(false));
    let scene_for_view = scene_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let scene_called = scene_for_view.clone();
        Box::new(
            TextView::new("Scene")
                .scene_keyboard_shortcut("scene.run", command_shortcut(), move || {
                    scene_called.store(true, Ordering::SeqCst);
                })
                .with_modal(true, || TextView::new("Modal")),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(!container.handle_input(key_k_event()));
    assert!(!scene_called.load(Ordering::SeqCst));
}

/// A command suppressed by a blocking modal must not be listed as available.
///
/// `resolve` already refuses to run it (see
/// `scene_shortcut_under_blocking_modal_is_suppressed`), but `snapshot`
/// filtered only on visibility and scope — so palettes, menus, and the
/// devtools `commands` dump all disagreed with what the keyboard actually did.
#[test]
fn command_snapshot_excludes_commands_blocked_by_a_modal() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(
            TextView::new("Underlying")
                // Window scope, so `visible_in_context` cannot be the reason it
                // is excluded — modal blocking is isolated as the only cause.
                .window_keyboard_shortcut("app.save", command_shortcut(), || {})
                .with_modal(true, || TextView::new("Modal")),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Precondition: the keyboard genuinely refuses it.
    assert!(!container.handle_input(key_k_event()));

    let snapshot = container.command_snapshot();
    assert!(
        !snapshot
            .commands
            .iter()
            .any(|descriptor| descriptor.command.id() == "app.save"),
        "a modal-blocked command must not be listed as available, got {:?}",
        snapshot
            .commands
            .iter()
            .map(|descriptor| descriptor.command.id().to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn modal_scene_shortcut_beats_suppressed_underlying_scene_shortcut() {
    let (handle, tx) = test_runtime_and_channel();
    let scene_called = Arc::new(AtomicBool::new(false));
    let modal_called = Arc::new(AtomicBool::new(false));
    let scene_for_view = scene_called.clone();
    let modal_for_view = modal_called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let scene_called = scene_for_view.clone();
        let modal_called = modal_for_view.clone();
        Box::new(
            TextView::new("Scene")
                .scene_keyboard_shortcut("scene.run", command_shortcut(), move || {
                    scene_called.store(true, Ordering::SeqCst);
                })
                .with_modal(true, move || {
                    let modal_called = modal_called.clone();
                    TextView::new("Modal").scene_keyboard_shortcut(
                        "modal.run",
                        command_shortcut(),
                        move || modal_called.store(true, Ordering::SeqCst),
                    )
                }),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(!scene_called.load(Ordering::SeqCst));
    assert!(modal_called.load(Ordering::SeqCst));
}

#[test]
fn modal_available_application_shortcut_runs_through_blocking_modal() {
    let (handle, tx) = test_runtime_and_channel();
    let called = Arc::new(AtomicBool::new(false));
    let called_for_view = called.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let called = called_for_view.clone();
        Box::new(
            TextView::new("Scene")
                .keyboard_command(
                    CommandBinding::new(Command::new("app.help"), command_shortcut())
                        .application()
                        .available_in_modal(),
                    move || called.store(true, Ordering::SeqCst),
                )
                .with_modal(true, || TextView::new("Modal")),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(320.0, 200.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    assert!(container.handle_input(key_k_event()));
    assert!(called.load(Ordering::SeqCst));
}
