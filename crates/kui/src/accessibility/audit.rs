//! Accessibility audit helper.
//!
//! [`audit_accessibility`] walks a [`ViewContainer`]'s element tree and reports
//! structural a11y issues that are easy to introduce by accident: focusable
//! elements with no semantic role, interactive elements with no accessible
//! name, focusable elements buried inside a `disabled` parent that forgot to
//! propagate disablement, and so on. Designed for use in `kui-preview`,
//! pre-release CI, and as a debug overlay seam.
//!
//! The audit is intentionally conservative — it never flags an issue based on
//! visual properties alone (color contrast is intentionally *not* checked
//! here, since text/background colors live behind multiple layers of style
//! resolution). All checks operate on the same metadata that AccessKit
//! ultimately receives.

use crate::AnyElement;
use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AnnouncementPriority,
};
use crate::interaction::{ElementId, FocusBehavior};
use crate::view_host::ViewContainer;

/// One audit finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yIssue {
    /// Severity bucket. Errors block release; warnings should be triaged.
    pub severity: A11ySeverity,
    /// Specific check that fired.
    pub kind: A11yIssueKind,
    /// Element path from the tree root (`[child_index, ...]`). Stable across
    /// runs of the same view tree, useful for de-duplication.
    pub path: Vec<usize>,
    /// Stable element id, when the offending element exposes one.
    pub element_id: Option<ElementId>,
    /// Role reported by the element, if any. `None` means the element exposed
    /// no [`AccessibilityNode`] at all.
    pub role: Option<AccessibilityRole>,
}

/// Severity bucket for an [`A11yIssue`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11ySeverity {
    /// Definitely broken — assistive tech will perceive the wrong thing.
    Error,
    /// Likely broken but conservative — worth a human look before shipping.
    Warning,
}

/// Kind of accessibility issue surfaced by [`audit_accessibility`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A11yIssueKind {
    /// Element accepts keyboard focus but exposes no [`AccessibilityNode`].
    /// AT users will land on it with no announcement of what it is.
    FocusableMissingRole,
    /// Element exposes interactive actions (Press / SetValue) but no name.
    /// AT will read out role only ("button", "text input"), not what the
    /// control does.
    InteractiveMissingName,
    /// Element exposes a value-bearing role (TextField, ComboBox, Slider…)
    /// without a value. Almost always a bug — even an empty TextField
    /// should report `value: ""` so AT can announce the cursor target.
    ValueRoleMissingValue,
    /// Live region was declared but the node has no text content. The first
    /// real announcement will be silent.
    LiveRegionMissingName,
    /// Element is interactive (Press) and not disabled, yet not reachable
    /// by keyboard (focus_behavior is None). Usually a forgotten
    /// `.focus_behavior(...)` on a custom composite.
    InteractiveNotKeyboardReachable,
    /// A table node omits its logical row and column counts.
    TableMissingCounts,
    /// A table cell or header omits its logical row and column indices.
    TableItemMissingIndices,
}

impl A11yIssueKind {
    /// One-line description suitable for printing in CI logs.
    pub const fn message(&self) -> &'static str {
        match self {
            Self::FocusableMissingRole => {
                "focusable element exposes no accessibility role; screen readers will skip or mis-announce it"
            }
            Self::InteractiveMissingName => {
                "interactive element has no accessible name; screen readers will only announce its role"
            }
            Self::ValueRoleMissingValue => {
                "value-bearing role has no value; AT cannot report current state"
            }
            Self::LiveRegionMissingName => {
                "live-region node has no text; the next update will be silent"
            }
            Self::InteractiveNotKeyboardReachable => {
                "element exposes a Press action but is not keyboard-focusable"
            }
            Self::TableMissingCounts => "table node has no logical row and column counts",
            Self::TableItemMissingIndices => {
                "table cell or header has no logical row and column indices"
            }
        }
    }

    /// Default severity for this kind. Returned when [`A11yIssue::severity`]
    /// is needed without re-running the audit.
    pub const fn default_severity(&self) -> A11ySeverity {
        match self {
            Self::FocusableMissingRole | Self::InteractiveMissingName => A11ySeverity::Error,
            Self::ValueRoleMissingValue
            | Self::LiveRegionMissingName
            | Self::InteractiveNotKeyboardReachable
            | Self::TableMissingCounts
            | Self::TableItemMissingIndices => A11ySeverity::Warning,
        }
    }
}

impl std::fmt::Display for A11yIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "[{:?}] {} (path={:?}, role={:?}, id={:?})",
            self.severity,
            self.kind.message(),
            self.path,
            self.role,
            self.element_id,
        )
    }
}

/// Walk `container`'s element tree and return every [`A11yIssue`] found.
///
/// Pure read — does not mutate the container. Safe to call from a debug
/// overlay or test harness without disturbing layout/animation state. Order
/// of returned issues mirrors a depth-first pre-order traversal of the tree.
#[must_use]
pub fn audit_accessibility(container: &ViewContainer) -> Vec<A11yIssue> {
    let mut issues = Vec::new();
    if let Some(root) = container.reconciler().root() {
        let mut path = Vec::new();
        audit_element(root, &mut path, &mut issues);
    }
    issues
}

/// Walk an arbitrary element subtree and append issues. Exposed for tests
/// and for tools that want to audit a sub-region rather than a full container.
pub fn audit_element(element: &dyn AnyElement, path: &mut Vec<usize>, issues: &mut Vec<A11yIssue>) {
    let focus = element.focus_behavior();
    let a11y = element.accessibility();
    let element_id = Some(element.element_id());

    inspect_focus_vs_role(focus, a11y.as_ref(), path, element_id, issues);
    if let Some(node) = a11y.as_ref() {
        inspect_node(node, focus, path, element_id, issues);
    }

    if !element.is_semantic_boundary() {
        for (index, child) in element.children().iter().enumerate() {
            // Mirror the tree walk's a11y-only pruning: AccessKit never
            // receives these subtrees, so the audit must not lint them.
            if element.accessibility_child_hidden(index) {
                continue;
            }
            path.push(index);
            audit_element(child.as_ref(), path, issues);
            path.pop();
        }
    }
}

fn inspect_focus_vs_role(
    focus: FocusBehavior,
    a11y: Option<&AccessibilityNode>,
    path: &[usize],
    element_id: Option<ElementId>,
    issues: &mut Vec<A11yIssue>,
) {
    if focus.can_focus() && a11y.is_none() {
        issues.push(A11yIssue {
            severity: A11ySeverity::Error,
            kind: A11yIssueKind::FocusableMissingRole,
            path: path.to_vec(),
            element_id,
            role: None,
        });
    }
}

fn inspect_node(
    node: &AccessibilityNode,
    focus: FocusBehavior,
    path: &[usize],
    element_id: Option<ElementId>,
    issues: &mut Vec<A11yIssue>,
) {
    let push = |issues: &mut Vec<A11yIssue>, kind: A11yIssueKind| {
        let severity = kind.default_severity();
        issues.push(A11yIssue {
            severity,
            kind,
            path: path.to_vec(),
            element_id,
            role: Some(node.role),
        });
    };

    let interactive = node.actions.iter().any(|a| {
        matches!(
            a,
            AccessibilityAction::Press | AccessibilityAction::SetValue
        )
    });

    let name_blank = node.name.as_ref().is_none_or(|s| s.trim().is_empty());

    if interactive && name_blank {
        push(issues, A11yIssueKind::InteractiveMissingName);
    }

    if needs_value(node.role) && node.value.is_none() {
        push(issues, A11yIssueKind::ValueRoleMissingValue);
    }

    if matches!(
        node.live,
        Some(AnnouncementPriority::Polite | AnnouncementPriority::Assertive)
    ) && name_blank
    {
        push(issues, A11yIssueKind::LiveRegionMissingName);
    }

    let can_press = node
        .actions
        .iter()
        .any(|a| matches!(a, AccessibilityAction::Press));
    if can_press && !node.state.disabled && !focus.can_focus() {
        push(issues, A11yIssueKind::InteractiveNotKeyboardReachable);
    }

    if node.role == AccessibilityRole::Table
        && node
            .payload
            .as_ref()
            .and_then(crate::accessibility::RolePayload::as_table)
            .is_none()
    {
        push(issues, A11yIssueKind::TableMissingCounts);
    }

    if matches!(
        node.role,
        AccessibilityRole::Cell | AccessibilityRole::ColumnHeader | AccessibilityRole::RowHeader
    ) && node
        .payload
        .as_ref()
        .and_then(crate::accessibility::RolePayload::as_table_cell)
        .is_none()
    {
        push(issues, A11yIssueKind::TableItemMissingIndices);
    }
}

const fn needs_value(role: AccessibilityRole) -> bool {
    matches!(
        role,
        AccessibilityRole::TextField
            | AccessibilityRole::PasswordField
            | AccessibilityRole::SearchField
            | AccessibilityRole::Slider
            | AccessibilityRole::ProgressBar
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::accessibility::{
        AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
        AnnouncementPriority,
    };
    use crate::interaction::FocusBehavior;

    fn run(focus: FocusBehavior, a11y: Option<AccessibilityNode>) -> Vec<A11yIssue> {
        let mut issues = Vec::new();
        inspect_focus_vs_role(focus, a11y.as_ref(), &[], None, &mut issues);
        if let Some(node) = a11y.as_ref() {
            inspect_node(node, focus, &[], None, &mut issues);
        }
        issues
    }

    #[test]
    fn focusable_with_no_role_is_an_error() {
        let issues = run(FocusBehavior::focusable(), None);
        let issue = issues
            .iter()
            .find(|i| matches!(i.kind, A11yIssueKind::FocusableMissingRole))
            .expect("missing-role error");
        assert_eq!(issue.severity, A11ySeverity::Error);
    }

    #[test]
    fn unfocusable_with_no_role_is_silent() {
        let issues = run(FocusBehavior::None, None);
        assert!(issues.is_empty());
    }

    #[test]
    fn pressable_button_with_no_name_is_an_error() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::Button)
                    .action(AccessibilityAction::Press),
            ),
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::InteractiveMissingName))
        );
    }

    #[test]
    fn pressable_button_with_blank_name_is_an_error() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::Button)
                    .name("   ")
                    .action(AccessibilityAction::Press),
            ),
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::InteractiveMissingName))
        );
    }

    #[test]
    fn named_button_emits_no_issues() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::Button)
                    .name("Save")
                    .action(AccessibilityAction::Press),
            ),
        );
        assert!(issues.is_empty());
    }

    #[test]
    fn text_field_without_value_warns() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::TextField)
                    .name("Email")
                    .action(AccessibilityAction::SetValue),
            ),
        );
        let issue = issues
            .iter()
            .find(|i| matches!(i.kind, A11yIssueKind::ValueRoleMissingValue))
            .expect("missing-value warning");
        assert_eq!(issue.severity, A11ySeverity::Warning);
    }

    #[test]
    fn text_field_with_value_passes() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::TextField)
                    .name("Email")
                    .value("")
                    .action(AccessibilityAction::SetValue),
            ),
        );
        assert!(
            !issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::ValueRoleMissingValue))
        );
    }

    #[test]
    fn slider_without_value_warns() {
        let issues = run(
            FocusBehavior::focusable(),
            Some(
                AccessibilityNode::new(AccessibilityRole::Slider)
                    .name("Volume")
                    .action(AccessibilityAction::Focus),
            ),
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::ValueRoleMissingValue))
        );
    }

    #[test]
    fn table_without_logical_counts_warns() {
        let issues = run(
            FocusBehavior::None,
            Some(AccessibilityNode::new(AccessibilityRole::Table)),
        );

        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].severity, A11ySeverity::Warning);
        assert_eq!(
            issues[0].kind.message(),
            "table node has no logical row and column counts"
        );
    }

    #[test]
    fn table_cells_and_headers_without_logical_indices_warn() {
        for role in [
            AccessibilityRole::Cell,
            AccessibilityRole::ColumnHeader,
            AccessibilityRole::RowHeader,
        ] {
            let issues = run(FocusBehavior::None, Some(AccessibilityNode::new(role)));

            assert_eq!(issues.len(), 1, "role {role:?}");
            assert_eq!(issues[0].severity, A11ySeverity::Warning, "role {role:?}");
            assert_eq!(
                issues[0].kind.message(),
                "table cell or header has no logical row and column indices",
                "role {role:?}"
            );
        }
    }

    #[test]
    fn live_region_without_text_warns() {
        let issues = run(
            FocusBehavior::None,
            Some(
                AccessibilityNode::new(AccessibilityRole::Generic)
                    .live(AnnouncementPriority::Polite),
            ),
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::LiveRegionMissingName))
        );
    }

    #[test]
    fn live_region_with_text_passes() {
        let issues = run(
            FocusBehavior::None,
            Some(
                AccessibilityNode::new(AccessibilityRole::Generic)
                    .name("Saved")
                    .live(AnnouncementPriority::Polite),
            ),
        );
        assert!(
            !issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::LiveRegionMissingName))
        );
    }

    #[test]
    fn pressable_but_unfocusable_warns() {
        let issues = run(
            FocusBehavior::None,
            Some(
                AccessibilityNode::new(AccessibilityRole::Button)
                    .name("Save")
                    .action(AccessibilityAction::Press),
            ),
        );
        assert!(
            issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::InteractiveNotKeyboardReachable))
        );
    }

    #[test]
    fn disabled_pressable_does_not_warn_about_focus_reachability() {
        let issues = run(
            FocusBehavior::disabled(),
            Some(
                AccessibilityNode::new(AccessibilityRole::Button)
                    .name("Save")
                    .state(AccessibilityState {
                        focused: false,
                        selected: false,
                        toggled: None,
                        expanded: None,
                        multiselectable: false,
                        disabled: true,
                    })
                    .action(AccessibilityAction::Press),
            ),
        );
        assert!(
            !issues
                .iter()
                .any(|i| matches!(i.kind, A11yIssueKind::InteractiveNotKeyboardReachable))
        );
    }

    #[test]
    fn issue_kind_messages_are_non_empty() {
        for kind in [
            A11yIssueKind::FocusableMissingRole,
            A11yIssueKind::InteractiveMissingName,
            A11yIssueKind::ValueRoleMissingValue,
            A11yIssueKind::LiveRegionMissingName,
            A11yIssueKind::InteractiveNotKeyboardReachable,
            A11yIssueKind::TableMissingCounts,
            A11yIssueKind::TableItemMissingIndices,
        ] {
            assert!(!kind.message().is_empty());
        }
    }

    #[test]
    fn display_includes_severity_and_path() {
        let issue = A11yIssue {
            severity: A11ySeverity::Error,
            kind: A11yIssueKind::InteractiveMissingName,
            path: vec![1, 2, 3],
            element_id: None,
            role: Some(AccessibilityRole::Button),
        };
        let s = format!("{issue}");
        assert!(s.contains("Error"));
        assert!(s.contains("[1, 2, 3]"));
        assert!(s.contains("Button"));
    }
}
