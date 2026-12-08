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

/// A borrowed key converts as the owned one does: a short (inline) and a
/// long (heap) character string, an empty one, a named key, a key kui does
/// not name, an unidentified and a dead key. The translator reads a key
/// event's key by reference, so no `SmolStr` is cloned per key.
#[test]
fn key_from_a_borrowed_winit_key_matches_the_owned_one() {
    use winit::keyboard::{Key as WinitKey, NamedKey as WinitNamed, NativeKey};

    let long = "ü".repeat(16);
    assert!(long.len() > 23, "past SmolStr's inline buffer");
    let keys = [
        WinitKey::Character("a".into()),
        WinitKey::Character(long.as_str().into()),
        WinitKey::Character("".into()),
        WinitKey::Named(WinitNamed::Enter),
        WinitKey::Named(WinitNamed::F14),
        WinitKey::Named(WinitNamed::Hyper),
        WinitKey::Unidentified(NativeKey::Unidentified),
        WinitKey::Dead(Some('`')),
    ];
    let want = [
        Key::Character('a'),
        Key::Character('ü'),
        Key::Unidentified,
        Key::Named(NamedKey::Enter),
        Key::Named(NamedKey::F14),
        Key::Unidentified,
        Key::Unidentified,
        Key::Unidentified,
    ];
    for (key, want) in keys.iter().zip(want) {
        assert_eq!(Key::from(key), want, "{key:?} by reference");
        assert_eq!(Key::from(key.clone()), want, "{key:?} owned");
    }
}

/// Converting a key allocates nothing, a long (shared) string's too.
/// Cloning winit's key allocates nothing either: a long string is shared
/// by a reference count, so no allocation count tells a borrowed
/// conversion from a cloned one, and that the translator clones no key is
/// read off its code (F-561).
#[test]
fn a_key_converts_with_no_allocation() {
    use winit::keyboard::{Key as WinitKey, SmolStr};

    let keys = [
        WinitKey::Character(SmolStr::new_inline("a")),
        WinitKey::Character(SmolStr::new("a key's text longer than 23 bytes")),
    ];
    let WinitKey::Character(long) = &keys[1] else {
        unreachable!("a character key")
    };
    assert!(long.is_heap_allocated(), "a shared string");
    let before = crate::alloc_counter::thread_snapshot();
    for key in &keys {
        assert_eq!(Key::from(key), Key::Character('a'));
    }
    let borrowed = crate::alloc_counter::thread_snapshot().delta_since(before);
    assert!(borrowed.is_zero(), "a conversion allocated: {borrowed:?}");
    let before = crate::alloc_counter::thread_snapshot();
    for key in &keys {
        assert_eq!(Key::from(key.clone()), Key::Character('a'));
    }
    let cloned = crate::alloc_counter::thread_snapshot().delta_since(before);
    assert!(cloned.is_zero(), "a clone allocated: {cloned:?}");
}

// Tests for named_key
/// Every key winit names that kui names keeps its name, F13 to F20 (what a
/// macro pad sends) among them, as a key event's key too.
#[test]
fn named_key_from_winit_keeps_the_name() {
    use winit::keyboard::NamedKey as W;

    let named = [
        (W::Alt, NamedKey::Alt),
        (W::CapsLock, NamedKey::CapsLock),
        (W::Control, NamedKey::Control),
        (W::Shift, NamedKey::Shift),
        (W::Super, NamedKey::Super),
        (W::Enter, NamedKey::Enter),
        (W::Tab, NamedKey::Tab),
        (W::Space, NamedKey::Space),
        (W::ArrowUp, NamedKey::ArrowUp),
        (W::ArrowDown, NamedKey::ArrowDown),
        (W::ArrowLeft, NamedKey::ArrowLeft),
        (W::ArrowRight, NamedKey::ArrowRight),
        (W::Home, NamedKey::Home),
        (W::End, NamedKey::End),
        (W::PageUp, NamedKey::PageUp),
        (W::PageDown, NamedKey::PageDown),
        (W::Backspace, NamedKey::Backspace),
        (W::Delete, NamedKey::Delete),
        (W::Insert, NamedKey::Insert),
        (W::Escape, NamedKey::Escape),
        (W::F1, NamedKey::F1),
        (W::F2, NamedKey::F2),
        (W::F3, NamedKey::F3),
        (W::F4, NamedKey::F4),
        (W::F5, NamedKey::F5),
        (W::F6, NamedKey::F6),
        (W::F7, NamedKey::F7),
        (W::F8, NamedKey::F8),
        (W::F9, NamedKey::F9),
        (W::F10, NamedKey::F10),
        (W::F11, NamedKey::F11),
        (W::F12, NamedKey::F12),
        (W::F13, NamedKey::F13),
        (W::F14, NamedKey::F14),
        (W::F15, NamedKey::F15),
        (W::F16, NamedKey::F16),
        (W::F17, NamedKey::F17),
        (W::F18, NamedKey::F18),
        (W::F19, NamedKey::F19),
        (W::F20, NamedKey::F20),
        (W::NumLock, NamedKey::NumLock),
        (W::ScrollLock, NamedKey::ScrollLock),
        (W::PrintScreen, NamedKey::PrintScreen),
        (W::Pause, NamedKey::Pause),
        (W::ContextMenu, NamedKey::ContextMenu),
    ];
    for (winit, key) in named {
        assert_eq!(named_key(winit), Some(key), "{winit:?}");
        let event_key = Key::from(winit::keyboard::Key::Named(winit));
        assert_eq!(event_key, Key::Named(key), "{winit:?}");
    }
}

#[test]
fn named_key_from_winit_unknown_stays_unidentified() {
    use winit::keyboard::NamedKey as WinitNamed;

    assert_eq!(named_key(WinitNamed::BrowserBack), None);
    assert_eq!(named_key(WinitNamed::MediaPlay), None);
    assert_eq!(named_key(WinitNamed::F21), None, "past F20");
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

#[test]
fn physical_key_maps_to_and_from_hid_key_code() {
    use kui_types::KeyCode;
    let pairs = [
        (PhysicalKeyCode::KeyA, KeyCode::KEY_A),
        (PhysicalKeyCode::KeyB, KeyCode::KEY_B),
        (PhysicalKeyCode::Digit1, KeyCode::DIGIT_1),
        (PhysicalKeyCode::Numpad1, KeyCode::NUMPAD_1),
        (PhysicalKeyCode::NumpadEnter, KeyCode::NUMPAD_ENTER),
        (PhysicalKeyCode::Enter, KeyCode::ENTER),
        (PhysicalKeyCode::Escape, KeyCode::ESCAPE),
        (PhysicalKeyCode::F13, KeyCode::F13),
        (PhysicalKeyCode::F20, KeyCode::F20),
        (PhysicalKeyCode::F24, KeyCode::F24),
        (PhysicalKeyCode::ShiftLeft, KeyCode::SHIFT_LEFT),
        (PhysicalKeyCode::SuperRight, KeyCode::SUPER_RIGHT),
        (PhysicalKeyCode::Backquote, KeyCode::BACKQUOTE),
        (PhysicalKeyCode::IntlBackslash, KeyCode::INTL_BACKSLASH),
        (PhysicalKeyCode::IntlYen, KeyCode::INTL_YEN),
        (PhysicalKeyCode::IntlRo, KeyCode::INTL_RO),
        (PhysicalKeyCode::Lang1, KeyCode::LANG1),
        (PhysicalKeyCode::Lang2, KeyCode::LANG2),
        (PhysicalKeyCode::NumpadComma, KeyCode::NUMPAD_COMMA),
        (PhysicalKeyCode::AudioVolumeUp, KeyCode::AUDIO_VOLUME_UP),
    ];
    for (winit_code, hid) in pairs {
        assert_eq!(PhysicalKey::Code(winit_code).key_code(), Some(hid));
        assert_eq!(
            PhysicalKey::from_key_code(hid),
            PhysicalKey::Code(winit_code)
        );
    }
    assert_eq!(PhysicalKey::Unidentified.key_code(), None);
    assert_eq!(
        PhysicalKey::from_key_code(KeyCode(0)),
        PhysicalKey::Unidentified
    );
}

/// Every key winit names on macOS (each virtual key code it turns into a
/// [`PhysicalKeyCode`]) has a HID usage, so its press and release pair by
/// the physical key whatever Shift does to the character; Fn alone has
/// none on the keyboard page. The JIS Ro, Eisu and Kana keys winit leaves
/// unidentified, so they have no code to pair by.
#[cfg(target_os = "macos")]
#[test]
fn every_key_winit_names_on_macos_has_a_hid_usage() {
    use winit::platform::scancode::PhysicalKeyExtScancode;
    let mut named = 0;
    for scancode in 0..=0xFF {
        let winit::keyboard::PhysicalKey::Code(code) =
            winit::keyboard::PhysicalKey::from_scancode(scancode)
        else {
            continue;
        };
        named += 1;
        let key_code = PhysicalKey::Code(code).key_code();
        if code == PhysicalKeyCode::Fn {
            assert_eq!(key_code, None, "Fn is on no keyboard page");
        } else {
            assert!(key_code.is_some(), "{code:?} (0x{scancode:02X})");
        }
    }
    assert!(named > 100, "winit names {named} keys");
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
