//! Element queries over the harness's accessibility tree.
//!
//! Tests resolve interactive elements by their *user-observable* identity —
//! their accessibility label, role, or visible text — rather than chasing
//! framework-private internals. The query API mirrors React Testing Library
//! and Flutter's `find.byX` matchers.
//!
//! Preference order (from most stable to least):
//!
//! 1. [`Harness::find_by_text`](crate::Harness::find_by_text) — assert on
//!    visible copy. Survives all but breaking-copy changes.
//! 2. [`Harness::find_by_label`](crate::Harness::find_by_label) — accessible
//!    name. Use for icon-only buttons or controls whose visible text varies.
//! 3. [`Harness::find_by_role`](crate::Harness::find_by_role) — semantic
//!    role. Use for "the only Dialog on screen" assertions.
//! 4. [`Query`] fluent builder — combine multiple predicates.
//!
//! All queries operate on the
//! [`accesskit::TreeUpdate`](accesskit::TreeUpdate) produced by
//! [`Harness::accessibility_tree`](crate::Harness::accessibility_tree).

use accesskit::{Node, NodeId, Role};

use kui::accessibility::AccessibilityRole;
use kui::interaction::ElementId;
use kui::layout::{Point, Rect, Size};

use crate::Harness;

/// A resolved accessibility element, returned by the query helpers.
#[derive(Debug, Clone)]
pub struct ElementHandle {
    /// Framework element id, when the node was emitted by an element that
    /// carried one. Path-only synthetic groups (Generic containers around
    /// multi-child subtrees) report `None`.
    pub id: Option<ElementId>,
    /// Best-effort mapping from AccessKit's `Role` back to kui's
    /// [`AccessibilityRole`]. Unknown roles map to
    /// [`AccessibilityRole::Generic`].
    pub role: AccessibilityRole,
    /// Accessible name (label).
    pub label: Option<String>,
    /// Accessible value (e.g. slider position, text-field contents).
    pub value: Option<String>,
    /// Window-space bounds, if the node carries them. Path-only synthetic
    /// nodes always have bounds; element-id-based nodes can omit them when
    /// the element has no recorded layout yet.
    pub bounds: Option<Rect>,
}

impl ElementHandle {
    /// Bounds in window coordinates. Falls back to `Rect::ZERO` if the node
    /// had no recorded bounds — interaction helpers that need geometry
    /// should prefer querying
    /// [`Harness::bounds_of`](crate::Harness::bounds_of) with `self.id`.
    #[must_use]
    pub fn bounds_or_zero(&self) -> Rect {
        self.bounds.unwrap_or(Rect::ZERO)
    }

    /// Centre point of the handle's bounds, or `Point::ZERO` when bounds
    /// are unknown.
    #[must_use]
    pub fn center(&self) -> Point {
        self.bounds_or_zero().center()
    }
}

/// Fluent builder for accessibility tree queries.
///
/// Returned from [`Harness::query`](crate::Harness::query). Accumulates
/// predicates by chained method calls, then terminates with [`Self::first`],
/// [`Self::all`], [`Self::one`], or [`Self::count`].
#[derive(Clone)]
pub struct Query<'h> {
    harness: &'h Harness,
    label: Option<String>,
    label_contains: Option<String>,
    text: Option<String>,
    value: Option<String>,
    role: Option<AccessibilityRole>,
}

impl<'h> Query<'h> {
    pub(crate) fn new(harness: &'h Harness) -> Self {
        Self {
            harness,
            label: None,
            label_contains: None,
            text: None,
            value: None,
            role: None,
        }
    }

    /// Match nodes whose accessible label equals `s` exactly.
    #[must_use]
    pub fn with_label(mut self, s: &str) -> Self {
        self.label = Some(s.to_string());
        self
    }

    /// Match nodes whose accessible label contains `s` as a substring.
    #[must_use]
    pub fn with_label_contains(mut self, s: &str) -> Self {
        self.label_contains = Some(s.to_string());
        self
    }

    /// Match nodes whose visible text equals `s`. Restricted to nodes with
    /// role [`AccessibilityRole::Text`] (the role used by `TextView`).
    #[must_use]
    pub fn with_text(mut self, s: &str) -> Self {
        self.text = Some(s.to_string());
        self
    }

    /// Match nodes whose accessible value equals `s`.
    #[must_use]
    pub fn with_value(mut self, s: &str) -> Self {
        self.value = Some(s.to_string());
        self
    }

    /// Match nodes with the given accessibility role.
    #[must_use]
    pub fn with_role(mut self, role: AccessibilityRole) -> Self {
        self.role = Some(role);
        self
    }

    /// Number of matching elements.
    #[must_use]
    pub fn count(self) -> usize {
        self.collect().len()
    }

    /// First match in tree-walk order, or `None` if there are zero matches.
    #[must_use]
    pub fn first(self) -> Option<ElementHandle> {
        self.collect().into_iter().next()
    }

    /// All matching elements, in tree-walk order.
    #[must_use]
    pub fn all(self) -> Vec<ElementHandle> {
        self.collect()
    }

    /// Assert that exactly one element matches and return it.
    ///
    /// # Panics
    ///
    /// Panics with a diagnostic listing the matches when zero or two or
    /// more elements match.
    #[must_use]
    pub fn one(self) -> ElementHandle {
        let predicates = self.predicate_string();
        let hits = self.collect();
        match hits.len() {
            0 => panic!(
                "kui-test: no accessibility node matched query [{predicates}].\n\
                 Tip: call `harness.query().<predicates>.all()` to see candidates, \
                 or `harness.accessibility_tree()` to inspect the full tree.",
            ),
            1 => hits.into_iter().next().expect("len checked"),
            n => panic!(
                "kui-test: query [{predicates}] matched {n} accessibility nodes; \
                 expected exactly one. Matches: {hits:#?}",
            ),
        }
    }

    fn collect(&self) -> Vec<ElementHandle> {
        if !self.has_predicates() {
            return Vec::new();
        }
        let tree = self.harness.accessibility_tree();
        tree.nodes
            .into_iter()
            .filter_map(|(id, node)| self.matches(&node).then(|| handle_from_node(id, &node)))
            .collect()
    }

    fn predicate_string(&self) -> String {
        let mut parts = Vec::new();
        if let Some(s) = &self.label {
            parts.push(format!("label == {s:?}"));
        }
        if let Some(s) = &self.label_contains {
            parts.push(format!("label contains {s:?}"));
        }
        if let Some(s) = &self.text {
            parts.push(format!("text == {s:?}"));
        }
        if let Some(s) = &self.value {
            parts.push(format!("value == {s:?}"));
        }
        if let Some(r) = &self.role {
            parts.push(format!("role == {r:?}"));
        }
        if parts.is_empty() {
            "*".to_string()
        } else {
            parts.join(", ")
        }
    }

    fn has_predicates(&self) -> bool {
        self.label.is_some()
            || self.label_contains.is_some()
            || self.text.is_some()
            || self.value.is_some()
            || self.role.is_some()
    }

    fn matches(&self, node: &Node) -> bool {
        // The implicit root window node is never an interesting match.
        if node.role() == Role::Window {
            return false;
        }
        if let Some(want) = &self.label
            && node.label() != Some(want.as_str())
        {
            return false;
        }
        if let Some(want) = &self.label_contains
            && !node.label().is_some_and(|l| l.contains(want))
        {
            return false;
        }
        if let Some(want) = &self.text {
            if node.role() != Role::Label {
                return false;
            }
            if node.label() != Some(want.as_str()) {
                return false;
            }
        }
        if let Some(want) = &self.value
            && node.value() != Some(want.as_str())
        {
            return false;
        }
        if let Some(want) = &self.role
            && node.role() != want.to_accesskit()
        {
            return false;
        }
        true
    }
}

fn handle_from_node(id: NodeId, node: &Node) -> ElementHandle {
    let element_id = element_id_from_node_id(id);
    let bounds = node.bounds().map(|r| {
        Rect::new(
            Point::new(r.x0 as f32, r.y0 as f32),
            Size::new((r.x1 - r.x0) as f32, (r.y1 - r.y0) as f32),
        )
    });
    ElementHandle {
        id: element_id,
        role: role_from_accesskit(node.role()),
        label: node.label().map(|s| s.to_string()),
        value: node.value().map(|s| s.to_string()),
        bounds,
    }
}

/// AccessKit `NodeId`s with the high bit clear are direct framework
/// `ElementId` reflections (see
/// `kui::accessibility::node_id_for_element`). The high-bit-set range is
/// reserved for synthetic path-based ids and live-region announcements,
/// which carry no kui element identity.
fn element_id_from_node_id(id: NodeId) -> Option<ElementId> {
    if id.0 & 0x8000_0000_0000_0000 == 0 {
        Some(ElementId::from_raw(id.0))
    } else {
        None
    }
}

/// Best-effort reverse map from AccessKit `Role` to kui's
/// [`AccessibilityRole`]. Unknown roles fall back to
/// [`AccessibilityRole::Generic`].
fn role_from_accesskit(role: Role) -> AccessibilityRole {
    match role {
        Role::Label => AccessibilityRole::Text,
        Role::Image => AccessibilityRole::Image,
        Role::TextInput | Role::MultilineTextInput => AccessibilityRole::TextField,
        Role::PasswordInput => AccessibilityRole::PasswordField,
        Role::Button | Role::DefaultButton => AccessibilityRole::Button,
        Role::CheckBox => AccessibilityRole::CheckBox,
        Role::Switch => AccessibilityRole::Switch,
        Role::RadioButton => AccessibilityRole::Radio,
        Role::RadioGroup => AccessibilityRole::RadioGroup,
        Role::Slider => AccessibilityRole::Slider,
        Role::ProgressIndicator => AccessibilityRole::ProgressBar,
        Role::Tab => AccessibilityRole::Tab,
        Role::TabList => AccessibilityRole::TabList,
        Role::Menu => AccessibilityRole::Menu,
        Role::MenuItem => AccessibilityRole::MenuItem,
        Role::Dialog => AccessibilityRole::Dialog,
        Role::Link => AccessibilityRole::Link,
        Role::SearchInput => AccessibilityRole::SearchField,
        Role::List => AccessibilityRole::List,
        Role::ListItem => AccessibilityRole::ListItem,
        Role::Tree => AccessibilityRole::Tree,
        Role::TreeItem => AccessibilityRole::TreeItem,
        Role::Table => AccessibilityRole::Table,
        Role::Row => AccessibilityRole::Row,
        Role::Cell => AccessibilityRole::Cell,
        Role::ColumnHeader => AccessibilityRole::ColumnHeader,
        Role::RowHeader => AccessibilityRole::RowHeader,
        _ => AccessibilityRole::Generic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_header_roles_round_trip_from_accesskit() {
        assert_eq!(
            role_from_accesskit(Role::ColumnHeader),
            AccessibilityRole::ColumnHeader
        );
        assert_eq!(
            role_from_accesskit(Role::RowHeader),
            AccessibilityRole::RowHeader
        );
    }
}
