//! Target resolution for the devtools channel.
//!
//! Resolves a [`Target`] against the live container's accessibility tree
//! (label / role / text matches) or its `.key(...)` hash index (key matches),
//! and summarizes nodes for `Find` / `Tree`. The resolved point handed to the
//! input verbs in [`super::executor`] is the centre of the target's bounds.

use accesskit::{Node, NodeId, Role};

use crate::component::Key;
use crate::interaction::ElementId;
use crate::layout::Rect;
use crate::view_host::ViewContainer;

use super::command::{NodeSummary, Target};

/// Build node summaries from the live AccessKit tree.
pub(super) fn tree_summaries(c: &ViewContainer) -> Vec<NodeSummary> {
    let update = c.accessibility_tree_update();
    update
        .nodes
        .iter()
        .map(|(id, node)| summarize(*id, node))
        .collect()
}

/// Resolve a target to the centre of its bounds, in view space.
pub(crate) fn resolve_point(c: &ViewContainer, target: &Target) -> Option<(f32, f32)> {
    if let Target::Point { x, y } = target {
        return Some((*x, *y));
    }
    resolve_bounds(c, target).map(|b| (b[0] + b[2] / 2.0, b[1] + b[3] / 2.0))
}

/// Resolve a target to a `NodeSummary` (for `Find`).
pub(super) fn resolve_node(c: &ViewContainer, target: &Target) -> Option<NodeSummary> {
    match target {
        Target::Key(k) => {
            let (id, rect) = resolve_key_hash(c, k)?;
            Some(NodeSummary {
                id: Some(id.raw()),
                role: "generic".into(),
                label: None,
                value: None,
                bounds: Some([rect.left(), rect.top(), rect.width(), rect.height()]),
            })
        }
        Target::Point { x, y } => Some(NodeSummary {
            id: None,
            role: "generic".into(),
            label: None,
            value: None,
            bounds: Some([*x, *y, 0.0, 0.0]),
        }),
        _ => {
            let update = c.accessibility_tree_update();
            update
                .nodes
                .iter()
                .find(|(_, n)| matches(target, n))
                .map(|(id, n)| summarize(*id, n))
        }
    }
}

/// Resolve a wire string key against the element key-hash index.
///
/// A `Target::Key` carries an owned `String`, but a view authoring `.key(...)`
/// with a `&'static str` literal hashes its key as [`Key::Static`] — a
/// different hash from [`Key::String`] for the same text. The wire can't know
/// which variant the view used, so try the static-literal hash first (the
/// common case for hand-authored keys), then the owned-string hash.
fn resolve_key_hash(c: &ViewContainer, key: &str) -> Option<(ElementId, Rect)> {
    let (static_hash, string_hash) = Key::string_key_hashes(key);
    c.find_element_by_key_hash(static_hash)
        .or_else(|| c.find_element_by_key_hash(string_hash))
}

fn resolve_bounds(c: &ViewContainer, target: &Target) -> Option<[f32; 4]> {
    resolve_node(c, target).and_then(|n| n.bounds)
}

fn matches(target: &Target, node: &Node) -> bool {
    if node.role() == Role::Window {
        return false;
    }
    match target {
        Target::Label(s) => node.label() == Some(s.as_str()),
        Target::Text(s) => node.role() == Role::Label && node.label() == Some(s.as_str()),
        Target::Role(s) => role_name(node.role()) == s.as_str(),
        Target::Key(_) | Target::Point { .. } => false,
    }
}

fn summarize(id: NodeId, node: &Node) -> NodeSummary {
    let bounds = node.bounds().map(|r| {
        [
            r.x0 as f32,
            r.y0 as f32,
            (r.x1 - r.x0) as f32,
            (r.y1 - r.y0) as f32,
        ]
    });
    NodeSummary {
        id: Some(id.0),
        role: role_name(node.role()).to_string(),
        label: node.label().map(str::to_string),
        value: node.value().map(str::to_string),
        bounds,
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Button => "button",
        Role::Label => "label",
        Role::CheckBox => "check_box",
        Role::Link => "link",
        Role::Window => "window",
        _ => "generic",
    }
}
