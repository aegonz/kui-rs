use super::*;

#[test]
fn modifiers_empty() {
    let mods = Modifiers::empty();
    assert!(mods.is_empty());
    assert!(!mods.shift);
    assert!(!mods.control);
    assert!(!mods.alt);
    assert!(!mods.super_key);
}

#[test]
fn modifiers_not_empty_shift() {
    let mods = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(!mods.is_empty());
}

#[test]
fn modifiers_not_empty_control() {
    let mods = Modifiers {
        control: true,
        ..Default::default()
    };
    assert!(!mods.is_empty());
}

#[test]
fn modifiers_not_empty_alt() {
    let mods = Modifiers {
        alt: true,
        ..Default::default()
    };
    assert!(!mods.is_empty());
}

#[test]
fn modifiers_not_empty_super() {
    let mods = Modifiers {
        super_key: true,
        ..Default::default()
    };
    assert!(!mods.is_empty());
}

#[test]
fn key_display() {
    assert_eq!(format!("{}", Key::Character('a')), "a");
    assert_eq!(format!("{}", Key::Named(NamedKey::Enter)), "Enter");
    assert_eq!(format!("{}", Key::Unidentified), "Unidentified");
}

#[test]
fn key_display_special_chars() {
    assert_eq!(format!("{}", Key::Character('!')), "!");
    assert_eq!(format!("{}", Key::Character(' ')), " ");
    assert_eq!(format!("{}", Key::Character('ñ')), "ñ");
}

#[test]
fn command_or_control() {
    let ctrl_mods = Modifiers {
        control: true,
        ..Default::default()
    };

    let super_mods = Modifiers {
        super_key: true,
        ..Default::default()
    };

    // On non-macOS, control is the shortcut modifier
    #[cfg(not(target_os = "macos"))]
    {
        assert!(ctrl_mods.command_or_control());
        assert!(!super_mods.command_or_control());
    }

    // On macOS, super (command) is the shortcut modifier
    #[cfg(target_os = "macos")]
    {
        assert!(!ctrl_mods.command_or_control());
        assert!(super_mods.command_or_control());
    }
}

// Tests for From<winit::keyboard::Key>
#[test]
fn key_from_winit_character() {
    use winit::keyboard::Key as WinitKey;

    let winit_key = WinitKey::Character("a".into());
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Character('a'));
}

#[test]
fn key_from_winit_character_unicode() {
    use winit::keyboard::Key as WinitKey;

    let winit_key = WinitKey::Character("é".into());
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Character('é'));
}

#[test]
fn key_from_winit_character_multi_char_takes_first() {
    use winit::keyboard::Key as WinitKey;

    // Multi-character strings take the first character
    let winit_key = WinitKey::Character("abc".into());
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Character('a'));
}

#[test]
fn key_from_winit_character_empty_string() {
    use winit::keyboard::Key as WinitKey;

    let winit_key = WinitKey::Character("".into());
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Unidentified);
}

#[test]
fn key_from_winit_named() {
    use winit::keyboard::{Key as WinitKey, NamedKey as WinitNamed};

    let winit_key = WinitKey::Named(WinitNamed::Enter);
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Named(NamedKey::Enter));
}

#[test]
fn key_from_winit_unidentified() {
    use winit::keyboard::Key as WinitKey;

    let winit_key = WinitKey::Unidentified(winit::keyboard::NativeKey::Unidentified);
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Unidentified);
}

#[test]
fn key_from_winit_dead() {
    use winit::keyboard::Key as WinitKey;

    let winit_key = WinitKey::Dead(Some('`'));
    let key: Key = winit_key.into();
    assert_eq!(key, Key::Unidentified);
}

// Tests for From<winit::keyboard::NamedKey>
#[test]
fn named_key_from_winit_modifiers() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::Alt), NamedKey::Alt);
    assert_eq!(NamedKey::from(WinitNamed::CapsLock), NamedKey::CapsLock);
    assert_eq!(NamedKey::from(WinitNamed::Control), NamedKey::Control);
    assert_eq!(NamedKey::from(WinitNamed::Shift), NamedKey::Shift);
    assert_eq!(NamedKey::from(WinitNamed::Super), NamedKey::Super);
}

#[test]
fn named_key_from_winit_whitespace() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::Enter), NamedKey::Enter);
    assert_eq!(NamedKey::from(WinitNamed::Tab), NamedKey::Tab);
    assert_eq!(NamedKey::from(WinitNamed::Space), NamedKey::Space);
}

#[test]
fn named_key_from_winit_navigation() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::ArrowUp), NamedKey::ArrowUp);
    assert_eq!(NamedKey::from(WinitNamed::ArrowDown), NamedKey::ArrowDown);
    assert_eq!(NamedKey::from(WinitNamed::ArrowLeft), NamedKey::ArrowLeft);
    assert_eq!(NamedKey::from(WinitNamed::ArrowRight), NamedKey::ArrowRight);
    assert_eq!(NamedKey::from(WinitNamed::Home), NamedKey::Home);
    assert_eq!(NamedKey::from(WinitNamed::End), NamedKey::End);
    assert_eq!(NamedKey::from(WinitNamed::PageUp), NamedKey::PageUp);
    assert_eq!(NamedKey::from(WinitNamed::PageDown), NamedKey::PageDown);
}

#[test]
fn named_key_from_winit_editing() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::Backspace), NamedKey::Backspace);
    assert_eq!(NamedKey::from(WinitNamed::Delete), NamedKey::Delete);
    assert_eq!(NamedKey::from(WinitNamed::Insert), NamedKey::Insert);
}

#[test]
fn named_key_from_winit_function_keys() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::Escape), NamedKey::Escape);
    assert_eq!(NamedKey::from(WinitNamed::F1), NamedKey::F1);
    assert_eq!(NamedKey::from(WinitNamed::F2), NamedKey::F2);
    assert_eq!(NamedKey::from(WinitNamed::F3), NamedKey::F3);
    assert_eq!(NamedKey::from(WinitNamed::F4), NamedKey::F4);
    assert_eq!(NamedKey::from(WinitNamed::F5), NamedKey::F5);
    assert_eq!(NamedKey::from(WinitNamed::F6), NamedKey::F6);
    assert_eq!(NamedKey::from(WinitNamed::F7), NamedKey::F7);
    assert_eq!(NamedKey::from(WinitNamed::F8), NamedKey::F8);
    assert_eq!(NamedKey::from(WinitNamed::F9), NamedKey::F9);
    assert_eq!(NamedKey::from(WinitNamed::F10), NamedKey::F10);
    assert_eq!(NamedKey::from(WinitNamed::F11), NamedKey::F11);
    assert_eq!(NamedKey::from(WinitNamed::F12), NamedKey::F12);
}

#[test]
fn named_key_from_winit_lock_keys() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(NamedKey::from(WinitNamed::NumLock), NamedKey::NumLock);
    assert_eq!(NamedKey::from(WinitNamed::ScrollLock), NamedKey::ScrollLock);
}

#[test]
fn named_key_from_winit_misc() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(
        NamedKey::from(WinitNamed::PrintScreen),
        NamedKey::PrintScreen
    );
    assert_eq!(NamedKey::from(WinitNamed::Pause), NamedKey::Pause);
    assert_eq!(
        NamedKey::from(WinitNamed::ContextMenu),
        NamedKey::ContextMenu
    );
}

#[test]
fn named_key_from_winit_unknown_stays_unidentified() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(
        NamedKey::from(WinitNamed::BrowserBack),
        NamedKey::Unidentified
    );
    assert_eq!(
        NamedKey::from(WinitNamed::MediaPlay),
        NamedKey::Unidentified
    );
    assert_eq!(
        Key::from(winit::keyboard::Key::Named(WinitNamed::BrowserBack)),
        Key::Unidentified
    );
}

// Tests for From<winit::keyboard::ModifiersState>
#[test]
fn modifiers_from_winit_empty() {
    let winit_mods = winit::keyboard::ModifiersState::empty();
    let mods: Modifiers = winit_mods.into();
    assert!(mods.is_empty());
}

#[test]
fn modifiers_from_winit_shift() {
    let winit_mods = winit::keyboard::ModifiersState::SHIFT;
    let mods: Modifiers = winit_mods.into();
    assert!(mods.shift);
    assert!(!mods.control);
    assert!(!mods.alt);
    assert!(!mods.super_key);
}

#[test]
fn modifiers_from_winit_control() {
    let winit_mods = winit::keyboard::ModifiersState::CONTROL;
    let mods: Modifiers = winit_mods.into();
    assert!(!mods.shift);
    assert!(mods.control);
    assert!(!mods.alt);
    assert!(!mods.super_key);
}

#[test]
fn modifiers_from_winit_alt() {
    let winit_mods = winit::keyboard::ModifiersState::ALT;
    let mods: Modifiers = winit_mods.into();
    assert!(!mods.shift);
    assert!(!mods.control);
    assert!(mods.alt);
    assert!(!mods.super_key);
}

#[test]
fn modifiers_from_winit_super() {
    let winit_mods = winit::keyboard::ModifiersState::SUPER;
    let mods: Modifiers = winit_mods.into();
    assert!(!mods.shift);
    assert!(!mods.control);
    assert!(!mods.alt);
    assert!(mods.super_key);
}

#[test]
fn modifiers_from_winit_combined() {
    let winit_mods =
        winit::keyboard::ModifiersState::SHIFT | winit::keyboard::ModifiersState::CONTROL;
    let mods: Modifiers = winit_mods.into();
    assert!(mods.shift);
    assert!(mods.control);
    assert!(!mods.alt);
    assert!(!mods.super_key);
}

#[test]
fn physical_key_from_winit_code() {
    let key = PhysicalKey::from(winit::keyboard::PhysicalKey::Code(PhysicalKeyCode::KeyQ));
    assert_eq!(key, PhysicalKey::Code(PhysicalKeyCode::KeyQ));
}

#[test]
fn physical_key_from_winit_unidentified() {
    let key = PhysicalKey::from(winit::keyboard::PhysicalKey::Unidentified(
        winit::keyboard::NativeKeyCode::Unidentified,
    ));
    assert_eq!(key, PhysicalKey::Unidentified);
}

/// A physical key's scancode is macOS's virtual key code: A is 0, Q is
/// 12, the keypad's 1 is 83 and the digit row's is 18, so keys that type
/// the same character still differ. An unidentified key has none.
#[cfg(target_os = "macos")]
#[test]
fn a_physical_keys_scancode_is_the_virtual_key_code() {
    let code = |code| PhysicalKey::Code(code).scancode();
    assert_eq!(code(PhysicalKeyCode::KeyA), Some(0));
    assert_eq!(code(PhysicalKeyCode::KeyQ), Some(12));
    assert_eq!(code(PhysicalKeyCode::Digit1), Some(18));
    assert_eq!(code(PhysicalKeyCode::Numpad1), Some(83));
    // The ISO section key (0x0a) also comes as `Backquote`: one code for both.
    assert_eq!(code(PhysicalKeyCode::Backquote), Some(0x32));
    assert_eq!(code(PhysicalKeyCode::CapsLock), None);
    assert_eq!(PhysicalKey::Unidentified.scancode(), None);
}

// Tests for KeyboardEvent struct creation
#[test]
fn keyboard_event_pressed() {
    let event = KeyboardEvent::Pressed {
        key: Key::Character('a'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: false,
        text: Some("a".into()),
        command: None,
    };

    match event {
        KeyboardEvent::Pressed {
            key,
            physical_key,
            modifiers,
            repeat,
            text,
            command: _,
        } => {
            assert_eq!(key, Key::Character('a'));
            assert_eq!(physical_key, PhysicalKey::Unidentified);
            assert!(modifiers.is_empty());
            assert!(!repeat);
            assert_eq!(text, Some("a".into()));
        }
        _ => panic!("Expected Pressed event"),
    }
}

#[test]
fn keyboard_event_pressed_with_modifiers() {
    let mods = Modifiers {
        control: true,
        shift: true,
        ..Default::default()
    };
    let event = KeyboardEvent::Pressed {
        key: Key::Character('s'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: mods,
        repeat: false,
        text: None,
        command: None,
    };

    match event {
        KeyboardEvent::Pressed { modifiers, .. } => {
            assert!(modifiers.control);
            assert!(modifiers.shift);
        }
        _ => panic!("Expected Pressed event"),
    }
}

#[test]
fn keyboard_event_pressed_repeat() {
    let event = KeyboardEvent::Pressed {
        key: Key::Character('a'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: true,
        text: Some("a".into()),
        command: None,
    };

    match event {
        KeyboardEvent::Pressed { repeat, .. } => {
            assert!(repeat);
        }
        _ => panic!("Expected Pressed event"),
    }
}

#[test]
fn keyboard_event_released() {
    let event = KeyboardEvent::Released {
        key: Key::Named(NamedKey::Enter),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
    };

    match event {
        KeyboardEvent::Released {
            key,
            physical_key,
            modifiers,
        } => {
            assert_eq!(key, Key::Named(NamedKey::Enter));
            assert_eq!(physical_key, PhysicalKey::Unidentified);
            assert!(modifiers.is_empty());
        }
        _ => panic!("Expected Released event"),
    }
}

#[test]
fn keyboard_event_modifiers_changed() {
    let mods = Modifiers {
        alt: true,
        ..Default::default()
    };
    let event = KeyboardEvent::ModifiersChanged { modifiers: mods };

    match event {
        KeyboardEvent::ModifiersChanged { modifiers } => {
            assert!(modifiers.alt);
            assert!(!modifiers.shift);
        }
        _ => panic!("Expected ModifiersChanged event"),
    }
}

// Test Key equality and hashing
#[test]
fn key_equality() {
    assert_eq!(Key::Character('a'), Key::Character('a'));
    assert_ne!(Key::Character('a'), Key::Character('b'));
    assert_ne!(Key::Character('a'), Key::Named(NamedKey::Enter));
    assert_eq!(Key::Named(NamedKey::Enter), Key::Named(NamedKey::Enter));
    assert_eq!(Key::Unidentified, Key::Unidentified);
}

#[test]
fn key_hash() {
    use std::collections::HashSet;

    let mut set = HashSet::new();
    set.insert(Key::Character('a'));
    set.insert(Key::Character('b'));
    set.insert(Key::Named(NamedKey::Enter));

    assert!(set.contains(&Key::Character('a')));
    assert!(set.contains(&Key::Character('b')));
    assert!(set.contains(&Key::Named(NamedKey::Enter)));
    assert!(!set.contains(&Key::Character('c')));
}

#[test]
fn named_key_equality() {
    assert_eq!(NamedKey::Enter, NamedKey::Enter);
    assert_ne!(NamedKey::Enter, NamedKey::Tab);
}

#[test]
fn modifiers_equality() {
    let mods1 = Modifiers {
        shift: true,
        ..Default::default()
    };
    let mods2 = Modifiers {
        shift: true,
        ..Default::default()
    };
    let mods3 = Modifiers {
        control: true,
        ..Default::default()
    };

    assert_eq!(mods1, mods2);
    assert_ne!(mods1, mods3);
}

#[test]
fn keyboard_event_equality() {
    let event1 = KeyboardEvent::Pressed {
        key: Key::Character('a'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: false,
        text: Some("a".into()),
        command: None,
    };
    let event2 = KeyboardEvent::Pressed {
        key: Key::Character('a'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: false,
        text: Some("a".into()),
        command: None,
    };
    let event3 = KeyboardEvent::Pressed {
        key: Key::Character('b'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: false,
        text: Some("b".into()),
        command: None,
    };

    assert_eq!(event1, event2);
    assert_ne!(event1, event3);
}

// Test cloning
#[test]
fn key_clone() {
    let key = Key::Character('a');
    let cloned = key.clone();
    assert_eq!(key, cloned);
}

#[test]
fn modifiers_clone() {
    let mods = Modifiers {
        shift: true,
        control: true,
        ..Default::default()
    };
    let cloned = mods;
    assert_eq!(mods, cloned);
}

#[test]
fn keyboard_event_clone() {
    let event = KeyboardEvent::Pressed {
        key: Key::Character('a'),
        physical_key: PhysicalKey::Unidentified,
        modifiers: Modifiers::empty(),
        repeat: false,
        text: Some("a".into()),
        command: None,
    };
    let cloned = event.clone();
    assert_eq!(event, cloned);
}

#[test]
fn primary_shortcut_uses_platform_command_modifier() {
    let modifiers = Modifiers::primary_shortcut();

    assert!(modifiers.command_or_control());
    assert!(!modifiers.is_empty());
}
