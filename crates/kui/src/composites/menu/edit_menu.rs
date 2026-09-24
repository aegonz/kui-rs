//! Standard Copy / Cut / Paste menu items wired to the built-in text edit
//! commands. Pair with `ViewContainer::dispatch_command` in an `on_select`
//! handler to act on the focused field.
//!
//! Note: `dispatch_command` targets the currently focused element — menu glue
//! must ensure the field keeps (or regains) focus across the menu interaction,
//! or dispatch will be a quiet no-op.

use crate::composites::menu::MenuItem;
use crate::input::{Command, Key, Modifiers, Shortcut};

fn primary_shortcut_hint(ch: char) -> Shortcut {
    Shortcut::logical(Key::Character(ch), Modifiers::primary_shortcut())
}

/// The standard editing menu items (Copy, Cut, Paste).
///
/// Item ids equal the built-in command ids so `command_for_edit_menu_id` can
/// map them back. Each item carries a display shortcut hint (primary modifier +
/// C/X/V) matching the bindings text fields declare.
pub fn edit_menu_items() -> Vec<MenuItem> {
    vec![
        MenuItem::new(Command::TEXT_COPY_ID, "Copy").shortcut(primary_shortcut_hint('c')),
        MenuItem::new(Command::TEXT_CUT_ID, "Cut").shortcut(primary_shortcut_hint('x')),
        MenuItem::new(Command::TEXT_PASTE_ID, "Paste").shortcut(primary_shortcut_hint('v')),
    ]
}

/// Map an edit-menu item id back to the command it triggers.
pub fn command_for_edit_menu_id(id: &str) -> Option<Command> {
    match id {
        Command::TEXT_COPY_ID => Some(Command::text_copy()),
        Command::TEXT_CUT_ID => Some(Command::text_cut()),
        Command::TEXT_PASTE_ID => Some(Command::text_paste()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_carry_command_ids() {
        let items = edit_menu_items();
        let ids: Vec<_> = items.iter().map(|i| i.id.clone()).collect();
        assert_eq!(
            ids,
            vec![
                Command::TEXT_COPY_ID,
                Command::TEXT_CUT_ID,
                Command::TEXT_PASTE_ID
            ]
        );
        for item in &items {
            assert!(item.shortcut_hint().is_some());
        }
    }

    #[test]
    fn ids_map_back_to_commands() {
        assert_eq!(
            command_for_edit_menu_id(Command::TEXT_COPY_ID)
                .unwrap()
                .id(),
            "kui.text.copy"
        );
        assert_eq!(
            command_for_edit_menu_id(Command::TEXT_CUT_ID).unwrap().id(),
            "kui.text.cut"
        );
        assert_eq!(
            command_for_edit_menu_id(Command::TEXT_PASTE_ID)
                .unwrap()
                .id(),
            "kui.text.paste"
        );
        assert!(command_for_edit_menu_id("nope").is_none());
    }
}
