//! Accessibility metadata and AccessKit tree generation.
//!
//! kui exposes accessibility through AccessKit, which is the backend used by
//! custom Rust UI toolkits to bridge into platform accessibility APIs.

use std::fmt;

use accesskit::{Action, Affine, Node, NodeId, Role, Toggled, TreeId, TreeInfo, TreeUpdate};
pub use accesskit_winit::Adapter as AccessKitWinitAdapter;

mod announcements;
mod audit;
pub use announcements::{Announcement, AnnouncementPriority, Announcer, AnnouncerSink};
pub use audit::{A11yIssue, A11yIssueKind, A11ySeverity, audit_accessibility};

use crate::interaction::ElementId;
use crate::layout::Rect;

/// Stable AccessKit root node for a kui window tree.
pub const ROOT_NODE_ID: NodeId = NodeId(0);

/// Semantic role exposed by a kui element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilityRole {
    /// Generic container.
    Generic,
    /// Static text.
    Text,
    /// Static image or vector artwork.
    Image,
    /// Editable text field.
    TextField,
    /// Secure editable text field.
    PasswordField,
    /// Push button.
    Button,
    /// Two-state checkbox.
    CheckBox,
    /// Two-state on/off switch.
    Switch,
    /// Single radio button (one of an exclusive group).
    Radio,
    /// Group container holding mutually-exclusive radio buttons.
    RadioGroup,
    /// Slider for picking a value within a range.
    Slider,
    /// Progress indicator (determinate or indeterminate).
    ProgressBar,
    /// Tab list item.
    Tab,
    /// Tab list container.
    TabList,
    /// Menu container.
    Menu,
    /// Menu item.
    MenuItem,
    /// Modal or dialog container.
    Dialog,
    /// Hyperlink that navigates to another resource.
    Link,
    /// Search input field.
    SearchField,
    /// List container.
    List,
    /// List item.
    ListItem,
    /// Tree container (hierarchical disclosure list).
    Tree,
    /// Tree item.
    TreeItem,
    /// Tabular data container.
    Table,
    /// Table row.
    Row,
    /// Table cell.
    Cell,
    /// Header cell for one logical table column.
    ColumnHeader,
    /// Header cell for one logical table row.
    RowHeader,
    /// Scrollable viewport over larger content.
    ScrollView,
    /// One run of text inside a text control. Carries the per-character
    /// metrics AccessKit's text model needs (audit C-029); emitted as a
    /// virtual child of the owning text input.
    TextRun,
}

impl AccessibilityRole {
    /// Convert to an AccessKit role.
    #[inline]
    pub const fn to_accesskit(self) -> Role {
        match self {
            Self::Generic => Role::GenericContainer,
            Self::Text => Role::Label,
            Self::Image => Role::Image,
            Self::TextField => Role::TextInput,
            Self::PasswordField => Role::PasswordInput,
            Self::Button => Role::Button,
            Self::CheckBox => Role::CheckBox,
            Self::Switch => Role::Switch,
            Self::Radio => Role::RadioButton,
            Self::RadioGroup => Role::RadioGroup,
            Self::Slider => Role::Slider,
            Self::ProgressBar => Role::ProgressIndicator,
            Self::Tab => Role::Tab,
            Self::TabList => Role::TabList,
            Self::Menu => Role::Menu,
            Self::MenuItem => Role::MenuItem,
            Self::Dialog => Role::Dialog,
            Self::Link => Role::Link,
            Self::SearchField => Role::SearchInput,
            Self::List => Role::List,
            Self::ListItem => Role::ListItem,
            Self::Tree => Role::Tree,
            Self::TreeItem => Role::TreeItem,
            Self::Table => Role::Table,
            Self::Row => Role::Row,
            Self::Cell => Role::Cell,
            Self::ColumnHeader => Role::ColumnHeader,
            Self::RowHeader => Role::RowHeader,
            Self::ScrollView => Role::ScrollView,
            Self::TextRun => Role::TextRun,
        }
    }
}

/// Sort direction exposed by a table header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilitySortDirection {
    /// Values increase in display order.
    Ascending,
    /// Values decrease in display order.
    Descending,
    /// The source applies a non-standard ordering.
    Other,
}

impl AccessibilitySortDirection {
    #[inline]
    const fn to_accesskit(self) -> accesskit::SortDirection {
        match self {
            Self::Ascending => accesskit::SortDirection::Ascending,
            Self::Descending => accesskit::SortDirection::Descending,
            Self::Other => accesskit::SortDirection::Other,
        }
    }
}

/// Alignment requested when accessibility reveals retained or virtualized
/// table content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilityRevealAlignment {
    /// Move only far enough to make the target visible.
    Nearest,
    /// Align the target to the leading edge.
    Start,
    /// Center the target in the viewport.
    Center,
    /// Align the target to the trailing edge.
    End,
}

/// Accessibility action supported by an element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilityAction {
    /// Move keyboard focus to the element.
    Focus,
    /// Remove keyboard focus from the element.
    Blur,
    /// Invoke the element's primary action.
    Press,
    /// Replace the control's whole value (text or numeric).
    SetValue,
    /// Expand a collapsible element.
    Expand,
    /// Collapse an expandable element.
    Collapse,
    /// Step a numeric control up (VoiceOver adjust, UIA RangeValue).
    Increment,
    /// Step a numeric control down.
    Decrement,
    /// Scroll the viewport up (reveal content above).
    ScrollUp,
    /// Scroll the viewport down.
    ScrollDown,
    /// Scroll the viewport left.
    ScrollLeft,
    /// Scroll the viewport right.
    ScrollRight,
    /// Jump the viewport to an absolute scroll offset.
    SetScrollOffset,
}

impl AccessibilityAction {
    /// Convert to an AccessKit action.
    ///
    /// `SetValue` maps to [`Action::SetValue`] — the vocabulary every
    /// shipped platform adapter actually emits (macOS
    /// `setAccessibilityValue:`, UIA ValuePattern/RangeValue, AT-SPI).
    /// The old `ReplaceSelectedText` mapping advertised an action no
    /// adapter ever sends, leaving AT value-setting dead end-to-end
    /// (audit C-029).
    #[inline]
    pub const fn to_accesskit(self) -> Action {
        match self {
            Self::Focus => Action::Focus,
            Self::Blur => Action::Blur,
            Self::Press => Action::Click,
            Self::SetValue => Action::SetValue,
            Self::Expand => Action::Expand,
            Self::Collapse => Action::Collapse,
            Self::Increment => Action::Increment,
            Self::Decrement => Action::Decrement,
            Self::ScrollUp => Action::ScrollUp,
            Self::ScrollDown => Action::ScrollDown,
            Self::ScrollLeft => Action::ScrollLeft,
            Self::ScrollRight => Action::ScrollRight,
            Self::SetScrollOffset => Action::SetScrollOffset,
        }
    }
}

/// A platform accessibility action, resolved by the container to the
/// element that must perform it and normalized into kui vocabulary.
///
/// Delivered through [`Accessible::perform_accessibility_action`]; elements
/// service these by reusing the same mutation paths as pointer/keyboard
/// input (bindings, change callbacks, filters), never a forked one
/// (audit C-029/C-030/C-041).
///
/// [`Accessible::perform_accessibility_action`]:
///     crate::component::traits::Accessible::perform_accessibility_action
#[derive(Debug, Clone, PartialEq)]
pub enum AccessibilityActionRequest {
    /// Invoke the element's primary action through its normal mutation path.
    /// The container offers this direct semantic action before falling back to
    /// focus + command/keyboard activation for older controls.
    Press,
    /// Replace the element's whole textual value (dictation, AX scripting,
    /// UIA ValuePattern). Must run the element's normal input validation.
    SetValue(String),
    /// Replace the current selection (or insert at the caret) — AccessKit's
    /// `ReplaceSelectedText`, kept as an additional arm alongside
    /// [`Self::SetValue`].
    ReplaceSelectedText(String),
    /// Set a numeric control's value (UIA RangeValue.SetValue, AT-SPI).
    /// The element clamps/quantizes exactly like its other mutation paths.
    SetNumericValue(f64),
    /// Step a numeric control up by its step (VoiceOver adjust).
    Increment,
    /// Step a numeric control down by its step.
    Decrement,
    /// Activate the virtual accessibility child at `index` — the position
    /// in this element's `accessibility_virtual_children` emission order
    /// (audit C-041; menu rows, list rows).
    ActivateVirtualChild(usize),
    /// Scroll the viewport up by one page.
    ScrollUp,
    /// Scroll the viewport down by one page.
    ScrollDown,
    /// Scroll the viewport left by one page.
    ScrollLeft,
    /// Scroll the viewport right by one page.
    ScrollRight,
    /// Jump the viewport to an absolute offset in content coordinates.
    SetScrollOffset {
        /// Target horizontal offset.
        x: f32,
        /// Target vertical offset.
        y: f32,
    },
    /// Reveal one logical table coordinate. This framework/adapter bridge can
    /// address a cell that has not yet been emitted in the AccessKit tree.
    RevealTableCell {
        /// Zero-based logical row.
        row: u64,
        /// Zero-based logical column.
        column: u64,
        /// Requested placement within the table viewport.
        alignment: AccessibilityRevealAlignment,
    },
    /// Set both table axes from normalized fractions rather than deep pixel
    /// offsets. Handlers validate each fraction again because this enum is
    /// publicly constructible.
    SetTableScrollFraction {
        /// Horizontal fraction in `0.0..=1.0`.
        x: f64,
        /// Vertical fraction in `0.0..=1.0`.
        y: f64,
    },
}

/// Common accessibility states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AccessibilityState {
    /// Whether the element is focused.
    pub focused: bool,
    /// Whether the element is selected.
    pub selected: bool,
    /// Whether the element is toggled on/off.
    pub toggled: Option<bool>,
    /// Whether an expandable element is expanded (`Some(true)`), collapsed
    /// (`Some(false)`), or not expandable (`None`).
    pub expanded: Option<bool>,
    /// Whether this composite supports selecting more than one item.
    pub multiselectable: bool,
    /// Whether the element is disabled.
    pub disabled: bool,
}

/// Element accessibility metadata before conversion to AccessKit.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessibilityNode {
    /// Stable element id. Elements without ids are still represented by tree path.
    pub element_id: Option<ElementId>,
    /// Semantic role.
    pub role: AccessibilityRole,
    /// Accessible name.
    pub name: Option<String>,
    /// Current value for editable/value controls.
    pub value: Option<String>,
    /// Common states.
    pub state: AccessibilityState,
    /// Supported actions.
    pub actions: Vec<AccessibilityAction>,
    /// Bounds in logical window coordinates.
    ///
    /// KUI converts the completed accessibility tree to physical pixels at
    /// the window root before handing it to AccessKit. Producers must not
    /// pre-scale these bounds for the display scale factor.
    pub bounds: Option<Rect>,
    /// Live-region priority. When set, AT systems announce updates to this
    /// node's name/value as they happen.
    pub live: Option<AnnouncementPriority>,
    /// Optional structured payload describing role-specific data (slider
    /// range/step, progress determinate-ness, link target).
    pub payload: Option<RolePayload>,
    /// Caret/selection exposure for text controls (audit C-029). Positions
    /// reference this node's OWN virtual children by index — the container
    /// resolves them to the emitted `TextRun` node ids when it assembles
    /// the tree, because only it mints those ids.
    pub text_selection: Option<AccessibilityTextSelection>,
    /// Active child of a composite that retains framework focus itself.
    pub active_descendant: Option<ElementId>,
}

/// Caret/selection carried by a text control's [`AccessibilityNode`],
/// expressed against the control's virtual `TextRun` children.
///
/// `*_run` indexes into `accessibility_virtual_children` emission order;
/// `*_character` is a character (grapheme cluster) index within that run,
/// `0..=len`. A collapsed selection (caret only) has `anchor == focus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessibilityTextSelection {
    /// Virtual-child index of the run holding the selection anchor.
    pub anchor_run: usize,
    /// Character index of the anchor within its run.
    pub anchor_character: usize,
    /// Virtual-child index of the run holding the caret.
    pub focus_run: usize,
    /// Character index of the caret within its run.
    pub focus_character: usize,
}

/// Checked table-container payload. Fields stay private so invalid payloads
/// cannot be constructed outside [`RolePayload::table`].
///
/// AccessKit stores logical counts as `usize`. On 32-bit targets, counts above
/// `usize::MAX` are omitted rather than truncated; AccessKit has no text
/// fallback for counts, so those targets cannot expose the complete logical
/// table dimensions through the raw platform tree.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TablePayload {
    row_count: u64,
    column_count: u64,
    row_scroll_fraction: f64,
    column_scroll_fraction: f64,
}

impl TablePayload {
    /// Logical row count.
    pub const fn row_count(&self) -> u64 {
        self.row_count
    }

    /// Logical column count.
    pub const fn column_count(&self) -> u64 {
        self.column_count
    }

    /// Normalized vertical scroll position.
    pub const fn row_scroll_fraction(&self) -> f64 {
        self.row_scroll_fraction
    }

    /// Normalized horizontal scroll position.
    pub const fn column_scroll_fraction(&self) -> f64 {
        self.column_scroll_fraction
    }
}

/// Checked table-cell/header payload. Fields stay private so zero spans cannot
/// be constructed outside [`RolePayload::table_cell`].
///
/// AccessKit stores indices and spans as `usize`. On 32-bit targets, KUI emits
/// decimal text for overflowing indices, but overflowing spans are omitted;
/// no numeric value is ever clamped or truncated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableCellPayload {
    row_index: u64,
    column_index: u64,
    row_span: u64,
    column_span: u64,
    sort: Option<AccessibilitySortDirection>,
}

impl TableCellPayload {
    /// Zero-based logical row index.
    pub const fn row_index(&self) -> u64 {
        self.row_index
    }

    /// Zero-based logical column index.
    pub const fn column_index(&self) -> u64 {
        self.column_index
    }

    /// Nonzero logical row span.
    pub const fn row_span(&self) -> u64 {
        self.row_span
    }

    /// Nonzero logical column span.
    pub const fn column_span(&self) -> u64 {
        self.column_span
    }

    /// Optional sort direction, normally used only by headers.
    pub const fn sort(&self) -> Option<AccessibilitySortDirection> {
        self.sort
    }
}

/// Validation failure while building structured accessibility payload data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessibilityPayloadError {
    /// Vertical scroll fraction is NaN or infinite.
    NonFiniteRowScrollFraction,
    /// Vertical scroll fraction is outside `0.0..=1.0`.
    RowScrollFractionOutOfRange,
    /// Horizontal scroll fraction is NaN or infinite.
    NonFiniteColumnScrollFraction,
    /// Horizontal scroll fraction is outside `0.0..=1.0`.
    ColumnScrollFractionOutOfRange,
    /// A table cell cannot span zero rows.
    ZeroRowSpan,
    /// A table cell cannot span zero columns.
    ZeroColumnSpan,
}

impl fmt::Display for AccessibilityPayloadError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NonFiniteRowScrollFraction => "row scroll fraction must be finite",
            Self::RowScrollFractionOutOfRange => "row scroll fraction must be between zero and one",
            Self::NonFiniteColumnScrollFraction => "column scroll fraction must be finite",
            Self::ColumnScrollFractionOutOfRange => {
                "column scroll fraction must be between zero and one"
            }
            Self::ZeroRowSpan => "table cell row span must be nonzero",
            Self::ZeroColumnSpan => "table cell column span must be nonzero",
        })
    }
}

impl std::error::Error for AccessibilityPayloadError {}

/// Structured per-role data attached to an [`AccessibilityNode`].
///
/// The role enum stays unit-only so existing pattern matches keep working.
/// Composites that need to expose extra structure (slider min/max/step, link
/// hrefs, progress determinate-ness) attach it through this payload.
#[derive(Debug, Clone, PartialEq)]
pub enum RolePayload {
    /// Logical table dimensions and normalized anchored scroll position.
    Table(TablePayload),
    /// Logical coordinate, spans, and optional sort direction for a table
    /// cell or header.
    TableCell(TableCellPayload),
    /// Slider position with optional discrete step.
    Slider {
        /// Current value in `min..=max`.
        value: f32,
        /// Range minimum.
        min: f32,
        /// Range maximum.
        max: f32,
        /// Discrete step. `None` for a continuous slider.
        step: Option<f32>,
    },
    /// Progress indicator state.
    ProgressBar {
        /// Current normalized progress in `0.0..=1.0`. Ignored when
        /// `indeterminate` is `true`.
        value: f32,
        /// Whether the progress is unknown / indeterminate.
        indeterminate: bool,
    },
    /// Hyperlink target.
    Link {
        /// URL or URI the link navigates to.
        href: String,
    },
    /// Scrollable viewport state (audit C-030). Published on
    /// [`AccessibilityRole::ScrollView`] nodes so adapters can report
    /// scroll position and offer scroll actions.
    ScrollView {
        /// Current horizontal offset in `0.0..=max_x`.
        x: f32,
        /// Current vertical offset in `0.0..=max_y`.
        y: f32,
        /// Maximum horizontal offset (0 when the axis doesn't scroll).
        max_x: f32,
        /// Maximum vertical offset (0 when the axis doesn't scroll).
        max_y: f32,
    },
    /// Per-character metrics for a [`AccessibilityRole::TextRun`] node
    /// (audit C-029). AccessKit cannot derive these from the string —
    /// "character" means grapheme cluster, and word segmentation is the
    /// editor's own.
    TextRun {
        /// UTF-8 byte length of each character (grapheme cluster) in the
        /// node's `value`.
        character_lengths: Vec<u8>,
        /// Sorted start index (in characters) of each word. Capped at
        /// `u8::MAX` by the AccessKit wire format; starts beyond that are
        /// dropped, degrading word navigation on very long single runs.
        word_starts: Vec<u8>,
    },
}

impl RolePayload {
    /// Build a validated table payload.
    pub fn table(
        row_count: u64,
        column_count: u64,
        row_scroll_fraction: f64,
        column_scroll_fraction: f64,
    ) -> Result<Self, AccessibilityPayloadError> {
        validate_scroll_fraction(
            row_scroll_fraction,
            AccessibilityPayloadError::NonFiniteRowScrollFraction,
            AccessibilityPayloadError::RowScrollFractionOutOfRange,
        )?;
        validate_scroll_fraction(
            column_scroll_fraction,
            AccessibilityPayloadError::NonFiniteColumnScrollFraction,
            AccessibilityPayloadError::ColumnScrollFractionOutOfRange,
        )?;
        Ok(Self::Table(TablePayload {
            row_count,
            column_count,
            row_scroll_fraction,
            column_scroll_fraction,
        }))
    }

    /// Build a validated table-cell/header payload.
    pub const fn table_cell(
        row_index: u64,
        column_index: u64,
        row_span: u64,
        column_span: u64,
        sort: Option<AccessibilitySortDirection>,
    ) -> Result<Self, AccessibilityPayloadError> {
        if row_span == 0 {
            return Err(AccessibilityPayloadError::ZeroRowSpan);
        }
        if column_span == 0 {
            return Err(AccessibilityPayloadError::ZeroColumnSpan);
        }
        Ok(Self::TableCell(TableCellPayload {
            row_index,
            column_index,
            row_span,
            column_span,
            sort,
        }))
    }

    /// Inspect this payload as table-container data.
    pub const fn as_table(&self) -> Option<&TablePayload> {
        match self {
            Self::Table(payload) => Some(payload),
            _ => None,
        }
    }

    /// Inspect this payload as table-cell/header data.
    pub const fn as_table_cell(&self) -> Option<&TableCellPayload> {
        match self {
            Self::TableCell(payload) => Some(payload),
            _ => None,
        }
    }
}

fn validate_scroll_fraction(
    value: f64,
    non_finite: AccessibilityPayloadError,
    out_of_range: AccessibilityPayloadError,
) -> Result<(), AccessibilityPayloadError> {
    if !value.is_finite() {
        return Err(non_finite);
    }
    if !(0.0..=1.0).contains(&value) {
        return Err(out_of_range);
    }
    Ok(())
}

impl AccessibilityNode {
    /// Create metadata for a role.
    pub fn new(role: AccessibilityRole) -> Self {
        Self {
            element_id: None,
            role,
            name: None,
            value: None,
            state: AccessibilityState::default(),
            actions: Vec::new(),
            bounds: None,
            live: None,
            payload: None,
            text_selection: None,
            active_descendant: None,
        }
    }

    /// Attach a typed [`RolePayload`].
    #[must_use]
    pub fn payload(mut self, payload: RolePayload) -> Self {
        self.payload = Some(payload);
        self
    }

    /// Publish caret/selection anchored into this node's virtual
    /// `TextRun` children (audit C-029).
    #[must_use]
    pub fn text_selection(mut self, selection: AccessibilityTextSelection) -> Self {
        self.text_selection = Some(selection);
        self
    }

    /// Set the active descendant of a composite that retains focus itself.
    #[must_use]
    pub fn active_descendant(mut self, element_id: ElementId) -> Self {
        self.active_descendant = Some(element_id);
        self
    }

    /// Resolve [`Self::text_selection`] against the node ids the container
    /// minted for this node's virtual children, in emission order. Returns
    /// `None` when no selection is published or a run index is out of
    /// bounds (an authoring bug — better unpublished than a dangling
    /// AccessKit reference, which panics `accesskit_consumer`).
    pub fn resolve_text_selection(
        &self,
        virtual_ids: &[NodeId],
    ) -> Option<accesskit::TextSelection> {
        let selection = self.text_selection?;
        let anchor_node = *virtual_ids.get(selection.anchor_run)?;
        let focus_node = *virtual_ids.get(selection.focus_run)?;
        Some(accesskit::TextSelection {
            anchor: accesskit::TextPosition {
                node: anchor_node,
                character_index: selection.anchor_character,
            },
            focus: accesskit::TextPosition {
                node: focus_node,
                character_index: selection.focus_character,
            },
        })
    }

    /// Mark this node as a live region. Updates to its `name` or `value`
    /// will be announced by the platform's screen reader at the configured
    /// priority.
    #[must_use]
    pub fn live(mut self, priority: AnnouncementPriority) -> Self {
        self.live = Some(priority);
        self
    }

    /// Set stable element id.
    #[must_use]
    pub fn element_id(mut self, element_id: ElementId) -> Self {
        self.element_id = Some(element_id);
        self
    }

    /// Set accessible name.
    #[must_use]
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Set current value.
    #[must_use]
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    /// Set state.
    #[must_use]
    pub fn state(mut self, state: AccessibilityState) -> Self {
        self.state = state;
        self
    }

    /// Add one supported action.
    #[must_use]
    pub fn action(mut self, action: AccessibilityAction) -> Self {
        self.actions.push(action);
        self
    }

    /// Set bounds.
    #[must_use]
    pub fn bounds(mut self, bounds: Rect) -> Self {
        self.bounds = Some(bounds);
        self
    }

    /// Convert to an AccessKit node with the provided children.
    pub fn to_accesskit_node(&self, children: impl IntoIterator<Item = NodeId>) -> Node {
        let mut node = Node::new(self.role.to_accesskit());
        if let Some(name) = &self.name {
            node.set_label(name.clone());
        }
        if let Some(value) = &self.value {
            node.set_value(value.clone());
        }
        if self.state.disabled {
            node.set_disabled();
        }
        if self.state.selected {
            node.set_selected(true);
        }
        if let Some(toggled) = self.state.toggled {
            node.set_toggled(Toggled::from(toggled));
        }
        if let Some(expanded) = self.state.expanded {
            node.set_expanded(expanded);
        }
        if self.state.multiselectable {
            node.set_multiselectable();
        }
        if let Some(active_descendant) = self.active_descendant {
            node.set_active_descendant(node_id_for_element(active_descendant));
        }
        if let Some(bounds) = self.bounds {
            node.set_bounds(to_accesskit_rect(bounds));
        }
        for action in &self.actions {
            node.add_action(action.to_accesskit());
        }
        if let Some(priority) = self.live {
            node.set_live(priority.to_accesskit());
        }
        if let Some(payload) = &self.payload {
            apply_role_payload(&mut node, payload);
        }
        node.set_children(children.into_iter().collect::<Vec<_>>());
        node
    }
}

fn apply_role_payload(node: &mut Node, payload: &RolePayload) {
    match payload {
        RolePayload::Table(payload) => {
            if let Ok(row_count) = usize::try_from(payload.row_count) {
                node.set_row_count(row_count);
            }
            if let Ok(column_count) = usize::try_from(payload.column_count) {
                node.set_column_count(column_count);
            }
            node.set_scroll_y(payload.row_scroll_fraction);
            node.set_scroll_y_min(0.0);
            node.set_scroll_y_max(1.0);
            node.set_scroll_x(payload.column_scroll_fraction);
            node.set_scroll_x_min(0.0);
            node.set_scroll_x_max(1.0);
        }
        RolePayload::TableCell(payload) => {
            if let Ok(row_index) = usize::try_from(payload.row_index) {
                node.set_row_index(row_index);
            } else {
                node.set_row_index_text(payload.row_index.to_string());
            }
            if let Ok(column_index) = usize::try_from(payload.column_index) {
                node.set_column_index(column_index);
            } else {
                node.set_column_index_text(payload.column_index.to_string());
            }
            if let Ok(row_span) = usize::try_from(payload.row_span) {
                node.set_row_span(row_span);
            }
            if let Ok(column_span) = usize::try_from(payload.column_span) {
                node.set_column_span(column_span);
            }
            if let Some(sort) = payload.sort {
                node.set_sort_direction(sort.to_accesskit());
            }
        }
        RolePayload::Slider {
            value,
            min,
            max,
            step,
        } => {
            node.set_numeric_value(f64::from(*value));
            node.set_min_numeric_value(f64::from(*min));
            node.set_max_numeric_value(f64::from(*max));
            if let Some(step) = step {
                node.set_numeric_value_step(f64::from(*step));
            }
        }
        RolePayload::ProgressBar {
            value,
            indeterminate,
        } => {
            if !indeterminate {
                node.set_numeric_value(f64::from(*value));
                node.set_min_numeric_value(0.0);
                node.set_max_numeric_value(1.0);
            }
        }
        RolePayload::Link { href } => {
            node.set_url(href.clone());
        }
        RolePayload::ScrollView { x, y, max_x, max_y } => {
            node.set_scroll_x(f64::from(*x));
            node.set_scroll_x_min(0.0);
            node.set_scroll_x_max(f64::from(*max_x));
            node.set_scroll_y(f64::from(*y));
            node.set_scroll_y_min(0.0);
            node.set_scroll_y_max(f64::from(*max_y));
        }
        RolePayload::TextRun {
            character_lengths,
            word_starts,
        } => {
            node.set_character_lengths(character_lengths.clone());
            node.set_word_starts(word_starts.clone());
        }
    }
}

/// Convert a framework element id into a stable AccessKit node id.
#[inline]
pub const fn node_id_for_element(element_id: ElementId) -> NodeId {
    NodeId(element_id.raw())
}

/// Convert a kui rect to an AccessKit rect.
#[inline]
pub fn to_accesskit_rect(rect: Rect) -> accesskit::Rect {
    accesskit::Rect::new(
        rect.left() as f64,
        rect.top() as f64,
        rect.right() as f64,
        rect.bottom() as f64,
    )
}

/// Build an AccessKit tree update for a window: the window root, with
/// `root_children` as its children, and `nodes`.
///
/// The caller may leave out the nodes of a root child AccessKit already
/// holds and list only its root: AccessKit keeps a node it holds that the
/// update lists as a child (FW1''s by-subtree emit). Every other child must
/// be in `nodes`.
///
/// This is an assembly detail of [`crate::view_host::ViewContainer`], not a
/// public tree-construction API. Keeping it crate-private prevents downstream
/// code from bypassing KUI's authoritative viewport-scale boundary.
pub(crate) fn full_tree_update(
    root_children: Vec<NodeId>,
    mut nodes: Vec<(NodeId, Node)>,
    focus: NodeId,
    scale_factor: f64,
) -> TreeUpdate {
    let mut root = Node::new(Role::Window);
    root.set_children(root_children);
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    // KUI node bounds are logical points. AccessKit's cross-platform tree
    // contract requires final coordinates in physical pixels; platform
    // adapters then convert those pixels into their native coordinate space.
    // Apply that conversion once at the root so descendants and overlays use
    // one coordinate system without duplicating per-node transforms.
    if scale_factor != 1.0 {
        root.set_transform(Affine::scale(scale_factor));
    }
    nodes.push((ROOT_NODE_ID, root));

    TreeUpdate {
        nodes,
        tree: Some(TreeInfo {
            root: ROOT_NODE_ID,
            toolkit_name: Some("kui".to_string()),
            toolkit_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        }),
        tree_id: TreeId::ROOT,
        focus,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Point, Size};

    #[test]
    fn roles_and_actions_map_to_accesskit() {
        assert_eq!(AccessibilityRole::Button.to_accesskit(), Role::Button);
        assert_eq!(AccessibilityRole::Switch.to_accesskit(), Role::Switch);
        assert_eq!(AccessibilityRole::TextField.to_accesskit(), Role::TextInput);
        assert_eq!(
            AccessibilityRole::PasswordField.to_accesskit(),
            Role::PasswordInput
        );
        assert_eq!(AccessibilityRole::Link.to_accesskit(), Role::Link);
        assert_eq!(
            AccessibilityRole::SearchField.to_accesskit(),
            Role::SearchInput
        );
        assert_eq!(AccessibilityRole::List.to_accesskit(), Role::List);
        assert_eq!(AccessibilityRole::ListItem.to_accesskit(), Role::ListItem);
        assert_eq!(AccessibilityAction::Press.to_accesskit(), Action::Click);
        // audit C-029: SetValue must advertise the action adapters emit.
        // macOS/UIA/AT-SPI all speak Action::SetValue; ReplaceSelectedText
        // is never emitted by any shipped adapter.
        assert_eq!(
            AccessibilityAction::SetValue.to_accesskit(),
            Action::SetValue
        );
        // audit C-030: AT adjust + scroll vocabulary.
        assert_eq!(
            AccessibilityAction::Increment.to_accesskit(),
            Action::Increment
        );
        assert_eq!(
            AccessibilityAction::Decrement.to_accesskit(),
            Action::Decrement
        );
        assert_eq!(
            AccessibilityAction::ScrollUp.to_accesskit(),
            Action::ScrollUp
        );
        assert_eq!(
            AccessibilityAction::ScrollDown.to_accesskit(),
            Action::ScrollDown
        );
        assert_eq!(
            AccessibilityAction::ScrollLeft.to_accesskit(),
            Action::ScrollLeft
        );
        assert_eq!(
            AccessibilityAction::ScrollRight.to_accesskit(),
            Action::ScrollRight
        );
        assert_eq!(
            AccessibilityAction::SetScrollOffset.to_accesskit(),
            Action::SetScrollOffset
        );
        assert_eq!(
            AccessibilityRole::ScrollView.to_accesskit(),
            Role::ScrollView
        );
        assert_eq!(AccessibilityRole::TextRun.to_accesskit(), Role::TextRun);
    }

    #[test]
    fn column_and_row_header_roles_map_to_accesskit() {
        assert_eq!(
            AccessibilityRole::ColumnHeader.to_accesskit(),
            Role::ColumnHeader,
        );
        assert_eq!(AccessibilityRole::RowHeader.to_accesskit(), Role::RowHeader);
    }

    #[test]
    fn table_payload_maps_counts_and_normalized_scroll_axes() {
        let node = AccessibilityNode::new(AccessibilityRole::Table)
            .payload(
                RolePayload::table(1_000_000, 100_000, 0.75, 0.25).expect("valid table payload"),
            )
            .to_accesskit_node([]);

        assert_eq!(node.role(), Role::Table);
        assert_eq!(node.row_count(), Some(1_000_000));
        assert_eq!(node.column_count(), Some(100_000));
        assert_eq!(node.scroll_y(), Some(0.75));
        assert_eq!(node.scroll_y_min(), Some(0.0));
        assert_eq!(node.scroll_y_max(), Some(1.0));
        assert_eq!(node.scroll_x(), Some(0.25));
        assert_eq!(node.scroll_x_min(), Some(0.0));
        assert_eq!(node.scroll_x_max(), Some(1.0));
    }

    #[test]
    fn table_cell_payload_maps_indices_spans_and_each_sort_direction() {
        let cases = [
            (
                AccessibilitySortDirection::Ascending,
                accesskit::SortDirection::Ascending,
            ),
            (
                AccessibilitySortDirection::Descending,
                accesskit::SortDirection::Descending,
            ),
            (
                AccessibilitySortDirection::Other,
                accesskit::SortDirection::Other,
            ),
        ];

        for (sort, expected) in cases {
            let node = AccessibilityNode::new(AccessibilityRole::ColumnHeader)
                .payload(
                    RolePayload::table_cell(6, 7, 2, 3, Some(sort))
                        .expect("valid table-cell payload"),
                )
                .to_accesskit_node([]);

            assert_eq!(node.row_index(), Some(6));
            assert_eq!(node.column_index(), Some(7));
            assert_eq!(node.row_span(), Some(2));
            assert_eq!(node.column_span(), Some(3));
            assert_eq!(node.sort_direction(), Some(expected));
        }

        let unsorted = AccessibilityNode::new(AccessibilityRole::Cell)
            .payload(
                RolePayload::table_cell(1, 2, 1, 1, None)
                    .expect("valid unsorted table-cell payload"),
            )
            .to_accesskit_node([]);
        assert_eq!(unsorted.sort_direction(), None);
    }

    #[test]
    fn table_payload_rejects_non_finite_or_out_of_range_fractions() {
        assert_eq!(
            RolePayload::table(1, 1, f64::NAN, 0.0),
            Err(AccessibilityPayloadError::NonFiniteRowScrollFraction),
        );
        assert_eq!(
            RolePayload::table(1, 1, 0.0, f64::INFINITY),
            Err(AccessibilityPayloadError::NonFiniteColumnScrollFraction),
        );
        assert_eq!(
            RolePayload::table(1, 1, -f64::MIN_POSITIVE, 0.0),
            Err(AccessibilityPayloadError::RowScrollFractionOutOfRange),
        );
        assert_eq!(
            RolePayload::table(1, 1, 0.0, 1.0 + f64::EPSILON),
            Err(AccessibilityPayloadError::ColumnScrollFractionOutOfRange),
        );
    }

    #[test]
    fn table_cell_payload_rejects_each_zero_span() {
        assert_eq!(
            RolePayload::table_cell(0, 0, 0, 1, None),
            Err(AccessibilityPayloadError::ZeroRowSpan),
        );
        assert_eq!(
            RolePayload::table_cell(0, 0, 1, 0, None),
            Err(AccessibilityPayloadError::ZeroColumnSpan),
        );
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn table_payload_preserves_u64_max_on_64_bit_targets() {
        let table = AccessibilityNode::new(AccessibilityRole::Table)
            .payload(
                RolePayload::table(u64::MAX, u64::MAX, 0.0, 1.0)
                    .expect("valid maximum-count payload"),
            )
            .to_accesskit_node([]);
        assert_eq!(table.row_count(), Some(usize::MAX));
        assert_eq!(table.column_count(), Some(usize::MAX));

        let cell = AccessibilityNode::new(AccessibilityRole::Cell)
            .payload(
                RolePayload::table_cell(u64::MAX, u64::MAX, u64::MAX, u64::MAX, None)
                    .expect("valid maximum-index payload"),
            )
            .to_accesskit_node([]);
        assert_eq!(cell.row_index(), Some(usize::MAX));
        assert_eq!(cell.column_index(), Some(usize::MAX));
        assert_eq!(cell.row_span(), Some(usize::MAX));
        assert_eq!(cell.column_span(), Some(usize::MAX));
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn table_payload_omits_overflowing_numeric_properties_on_32_bit_targets() {
        let table = AccessibilityNode::new(AccessibilityRole::Table)
            .payload(
                RolePayload::table(u64::MAX, u64::MAX, 0.0, 1.0)
                    .expect("valid maximum-count payload"),
            )
            .to_accesskit_node([]);
        assert_eq!(table.row_count(), None);
        assert_eq!(table.column_count(), None);

        let cell = AccessibilityNode::new(AccessibilityRole::Cell)
            .payload(
                RolePayload::table_cell(0, 0, u64::MAX, u64::MAX, None)
                    .expect("valid maximum-span payload"),
            )
            .to_accesskit_node([]);
        assert_eq!(cell.row_span(), None);
        assert_eq!(cell.column_span(), None);
    }

    #[cfg(target_pointer_width = "32")]
    #[test]
    fn overflowing_cell_indices_use_text_without_truncation_on_32_bit_targets() {
        let node = AccessibilityNode::new(AccessibilityRole::Cell)
            .payload(
                RolePayload::table_cell(u64::MAX, u64::MAX, 1, 1, None)
                    .expect("valid maximum-index payload"),
            )
            .to_accesskit_node([]);

        assert_eq!(node.row_index(), None);
        assert_eq!(node.column_index(), None);
        assert_eq!(node.row_index_text(), Some("18446744073709551615"));
        assert_eq!(node.column_index_text(), Some("18446744073709551615"),);
    }

    #[test]
    fn table_node_maps_multiselectable_and_active_descendant() {
        let active = ElementId::new();
        let node = AccessibilityNode::new(AccessibilityRole::Table)
            .state(AccessibilityState {
                multiselectable: true,
                ..Default::default()
            })
            .active_descendant(active)
            .to_accesskit_node([]);

        assert!(node.is_multiselectable());
        assert_eq!(node.active_descendant(), Some(node_id_for_element(active)));
    }

    #[test]
    fn unsupported_platform_reveal_action_is_not_publicly_advertised() {
        let source = include_str!("mod.rs");
        let unsupported = concat!("ScrollInto", "View");
        assert!(
            !source.contains(unsupported),
            "the platform reveal action must not be public until container dispatch handles it"
        );
    }

    #[test]
    fn node_conversion_sets_role_name_value_state_bounds_and_actions() {
        let props = AccessibilityNode::new(AccessibilityRole::Button)
            .name("Save")
            .value("ready")
            .state(AccessibilityState {
                focused: true,
                selected: true,
                toggled: Some(true),
                expanded: None,
                multiselectable: false,
                disabled: true,
            })
            .action(AccessibilityAction::Press)
            .bounds(Rect::new(Point::new(1.0, 2.0), Size::new(3.0, 4.0)));

        let node = props.to_accesskit_node([NodeId(99)]);
        assert_eq!(node.role(), Role::Button);
        assert_eq!(node.label(), Some("Save"));
        assert_eq!(node.value(), Some("ready"));
        assert!(node.is_disabled());
        assert_eq!(node.is_selected(), Some(true));
        assert_eq!(node.toggled(), Some(Toggled::True));
        assert_eq!(
            node.bounds(),
            Some(to_accesskit_rect(props.bounds.unwrap()))
        );
        assert!(node.supports_action(Action::Click));
        assert_eq!(node.children(), &[NodeId(99)]);
    }

    #[test]
    fn slider_payload_writes_numeric_value_min_max_step() {
        let props =
            AccessibilityNode::new(AccessibilityRole::Slider).payload(RolePayload::Slider {
                value: 7.5,
                min: 0.0,
                max: 10.0,
                step: Some(0.5),
            });
        let node = props.to_accesskit_node([NodeId(1)]);
        assert_eq!(node.numeric_value(), Some(7.5));
        assert_eq!(node.min_numeric_value(), Some(0.0));
        assert_eq!(node.max_numeric_value(), Some(10.0));
        assert_eq!(node.numeric_value_step(), Some(0.5));
    }

    #[test]
    fn determinate_progress_payload_writes_normalized_value() {
        let props = AccessibilityNode::new(AccessibilityRole::ProgressBar).payload(
            RolePayload::ProgressBar {
                value: 0.5,
                indeterminate: false,
            },
        );
        let node = props.to_accesskit_node([NodeId(1)]);
        assert_eq!(node.numeric_value(), Some(0.5));
        assert_eq!(node.min_numeric_value(), Some(0.0));
        assert_eq!(node.max_numeric_value(), Some(1.0));
    }

    #[test]
    fn indeterminate_progress_payload_omits_numeric_value() {
        let props = AccessibilityNode::new(AccessibilityRole::ProgressBar).payload(
            RolePayload::ProgressBar {
                value: 0.0,
                indeterminate: true,
            },
        );
        let node = props.to_accesskit_node([NodeId(1)]);
        assert!(node.numeric_value().is_none());
    }

    #[test]
    fn text_run_payload_writes_character_lengths_and_word_starts() {
        let props = AccessibilityNode::new(AccessibilityRole::TextRun)
            .value("hi ho")
            .payload(RolePayload::TextRun {
                character_lengths: vec![1, 1, 1, 1, 1],
                word_starts: vec![0, 3],
            });
        let node = props.to_accesskit_node([]);
        assert_eq!(node.character_lengths(), [1, 1, 1, 1, 1]);
        assert_eq!(node.word_starts(), [0, 3]);
    }

    #[test]
    fn scroll_view_payload_writes_scroll_extents() {
        let props = AccessibilityNode::new(AccessibilityRole::ScrollView).payload(
            RolePayload::ScrollView {
                x: 5.0,
                y: 40.0,
                max_x: 10.0,
                max_y: 480.0,
            },
        );
        let node = props.to_accesskit_node([]);
        assert_eq!(node.scroll_x(), Some(5.0));
        assert_eq!(node.scroll_x_max(), Some(10.0));
        assert_eq!(node.scroll_y(), Some(40.0));
        assert_eq!(node.scroll_y_max(), Some(480.0));
        assert_eq!(node.scroll_y_min(), Some(0.0));
    }

    #[test]
    fn resolve_text_selection_maps_run_indexes_to_virtual_ids() {
        let props = AccessibilityNode::new(AccessibilityRole::TextField).text_selection(
            AccessibilityTextSelection {
                anchor_run: 0,
                anchor_character: 1,
                focus_run: 0,
                focus_character: 4,
            },
        );
        let resolved = props
            .resolve_text_selection(&[NodeId(77)])
            .expect("run 0 exists");
        assert_eq!(resolved.anchor.node, NodeId(77));
        assert_eq!(resolved.anchor.character_index, 1);
        assert_eq!(resolved.focus.node, NodeId(77));
        assert_eq!(resolved.focus.character_index, 4);

        // An out-of-bounds run index must resolve to None — a dangling
        // AccessKit text-position reference panics accesskit_consumer.
        assert!(props.resolve_text_selection(&[]).is_none());
    }

    #[test]
    fn link_payload_writes_url() {
        let props = AccessibilityNode::new(AccessibilityRole::Link).payload(RolePayload::Link {
            href: "https://example.com".to_string(),
        });
        let node = props.to_accesskit_node([NodeId(1)]);
        assert_eq!(node.url(), Some("https://example.com"));
    }

    #[test]
    fn expanded_state_maps_to_accesskit() {
        let collapsed = AccessibilityNode::new(AccessibilityRole::Button)
            .state(AccessibilityState {
                expanded: Some(false),
                ..Default::default()
            })
            .to_accesskit_node([]);
        assert_eq!(collapsed.is_expanded(), Some(false));

        let expanded = AccessibilityNode::new(AccessibilityRole::Button)
            .state(AccessibilityState {
                expanded: Some(true),
                ..Default::default()
            })
            .to_accesskit_node([]);
        assert_eq!(expanded.is_expanded(), Some(true));

        let unset = AccessibilityNode::new(AccessibilityRole::Button)
            .state(AccessibilityState::default())
            .to_accesskit_node([]);
        assert_eq!(unset.is_expanded(), None);
    }

    #[test]
    fn expand_collapse_actions_map_to_accesskit() {
        use accesskit::Action;
        assert_eq!(AccessibilityAction::Expand.to_accesskit(), Action::Expand);
        assert_eq!(
            AccessibilityAction::Collapse.to_accesskit(),
            Action::Collapse
        );
    }

    #[test]
    fn full_tree_update_includes_root_and_focus() {
        let child = NodeId(7);
        let update = full_tree_update(
            vec![child],
            vec![(child, Node::new(Role::Button))],
            child,
            1.0,
        );

        assert_eq!(update.tree_id, TreeId::ROOT);
        assert_eq!(update.focus, child);
        assert_eq!(
            update.tree.as_ref().map(|tree| tree.root),
            Some(ROOT_NODE_ID)
        );
        assert!(update.nodes.iter().any(|(id, _)| *id == ROOT_NODE_ID));
    }
}
