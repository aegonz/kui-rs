//! Wire protocol for the devtools channel. Line-delimited JSON: one
//! `DevtoolsCommand` per request line, one `DevtoolsResponse` per reply line.

use serde::{Deserialize, Serialize};

/// How a command targets an element. Resolved to view-space coordinates by
/// the executor before injecting input.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Accessible label (exact match), e.g. a button's `accessibility_label`.
    Label(String),
    /// `.key(...)` value hashed via `Key::hash_to_u64`.
    Key(String),
    /// Accessibility role name (snake_case of `AccessibilityRole`), first match.
    Role(String),
    /// A `Label`-role node whose text matches exactly.
    Text(String),
    /// Explicit view-space coordinate.
    Point { x: f32, y: f32 },
}

/// A command sent to a live window.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum DevtoolsCommand {
    /// Resolve a target to id + bounds without acting.
    Find { target: Target },
    /// Dump every accessibility node (id, role, label, value, bounds).
    Tree,
    /// Move the pointer without pressing (hover).
    Hover { target: Target },
    /// Left click (press + release) at the target.
    Click { target: Target },
    /// Press at `from`, move to `to`, release.
    Drag { from: Target, to: Target },
    /// Press the left pointer button at the target, leaving it held.
    PointerDown { target: Target },
    /// Move the pointer to the target without changing button state.
    PointerMove { target: Target },
    /// Release the left pointer button at the target.
    PointerUp { target: Target },
    /// Inject a window-focus lifecycle transition through normal input routing.
    WindowFocus { focused: bool },
    /// Type unicode text into the focused element.
    Type { text: String },
    /// Press + release a named key (e.g. "Enter", "Tab", "Escape").
    Key { name: String },
    /// Scroll by pixel delta at the target.
    Scroll { dx: f64, dy: f64, at: Target },
    /// Report hovered/focused element + cursor style.
    Cursor,
    /// Dump every command candidate with the reasons it would or would not
    /// resolve. Answers "why did this key do nothing?" without reading the tree.
    Commands,
    /// Pump rebuild/layout until the view settles (bounded).
    WaitIdle,
    /// (Phase 2) Render the current frame to a PNG at `path`.
    Screenshot { path: String },
}

/// A node summary returned by `Find`/`Tree`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NodeSummary {
    /// Raw `ElementId` value, when the node carries one.
    pub id: Option<u64>,
    /// Role name (snake_case).
    pub role: String,
    pub label: Option<String>,
    pub value: Option<String>,
    /// `[x, y, width, height]` in view space, when known.
    pub bounds: Option<[f32; 4]>,
}

/// One row of the `Commands` dump: a command candidate plus why it would or
/// would not resolve right now.
///
/// A key that does nothing is exactly a row with `scope_admitted: false`,
/// `modal_blocked: true`, or `enabled: false`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CommandSummary {
    pub id: String,
    pub title: String,
    /// Rendered shortcuts, e.g. `["Space"]`, `["Shift+ArrowLeft"]`.
    pub shortcuts: Vec<String>,
    /// Scope name (`Focused` / `Scene` / `Window` / `Application`).
    pub scope: String,
    /// Pre-order index path of the declaring element.
    pub path: Vec<usize>,
    /// Passes the scope test for the current focus path / active scene.
    pub scope_admitted: bool,
    /// Hidden by the topmost blocking modal.
    pub modal_blocked: bool,
    /// The validator's answer.
    pub enabled: bool,
}

/// Post-action interaction snapshot, appended to every input response so the
/// CLI can build an action transcript.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InteractionState {
    pub hovered: Option<u64>,
    pub focused: Option<u64>,
    #[serde(default)]
    pub captured: Option<u64>,
    #[serde(default)]
    pub pointer_session_holder: Option<u64>,
    #[serde(default)]
    pub pointer_session_routing: Option<String>,
    /// Debug string of the active `CursorStyle`.
    pub cursor: String,
}

/// Reply to a command.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum DevtoolsResponse {
    /// A target was resolved (Find, or the implicit resolution inside an action).
    Resolved { node: NodeSummary },
    /// Full tree dump.
    Tree { nodes: Vec<NodeSummary> },
    /// An input action succeeded; carries the resulting interaction state and
    /// whether the dispatch was handled.
    Acted {
        handled: bool,
        state: InteractionState,
    },
    /// Cursor/hover/focus query result.
    Cursor { state: InteractionState },
    /// `Commands` dump: every candidate with its elimination reasons.
    Commands { commands: Vec<CommandSummary> },
    /// `WaitIdle` settled after `iterations` pump cycles.
    Idle { iterations: u32 },
    /// `Screenshot` wrote a file.
    Wrote {
        path: String,
        width: u32,
        height: u32,
    },
    /// Command failed (e.g. target not found).
    Error { message: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_pointer_commands_round_trip_as_snake_case_json() {
        let target = Target::Point { x: 12.0, y: 34.0 };
        let cases = [
            (
                DevtoolsCommand::PointerDown {
                    target: target.clone(),
                },
                "pointer_down",
            ),
            (
                DevtoolsCommand::PointerMove {
                    target: target.clone(),
                },
                "pointer_move",
            ),
            (DevtoolsCommand::PointerUp { target }, "pointer_up"),
            (
                DevtoolsCommand::WindowFocus { focused: false },
                "window_focus",
            ),
            (DevtoolsCommand::Commands, "commands"),
        ];

        for (command, expected_tag) in cases {
            let encoded = serde_json::to_value(&command).expect("serialize devtools command");
            assert_eq!(encoded["cmd"], expected_tag);
            let decoded: DevtoolsCommand =
                serde_json::from_value(encoded.clone()).expect("deserialize devtools command");
            assert_eq!(
                serde_json::to_value(decoded).expect("reserialize devtools command"),
                encoded,
            );
        }
    }
}
