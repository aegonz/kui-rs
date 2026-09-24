use std::sync::Arc;

use kui::component::AnyView;
use kui::component::primitives::TextView;
use kui::composites::{
    AxisExtents, AxisGeometryError, RealizationBudget, ScrollPhysics, ScrollbarVisibility,
    TableIndex,
};
use kui::input::Modifiers;
use kui::style::Color;
use parking_lot::RwLock;

use crate::selection::TableSelectionController;
use crate::source::{
    IntentReceipt, IntentToken, TableColumnSource, TableDataError, TableDataSource, TableKey,
};

const DEFAULT_ROW_HEIGHT: f64 = 28.0;
const DEFAULT_HEADER_HEIGHT: f64 = 30.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowHeight(pub(crate) RowHeightKind);

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RowHeightKind {
    Uniform(f64),
    Estimated(f64),
}

impl RowHeight {
    pub fn uniform(extent: f64) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(extent)?;
        Ok(Self(RowHeightKind::Uniform(extent)))
    }

    pub fn estimated(extent: f64) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(extent)?;
        Ok(Self(RowHeightKind::Estimated(extent)))
    }

    pub(crate) fn axis(self, count: TableIndex) -> Result<AxisExtents, AxisGeometryError> {
        match self.0 {
            RowHeightKind::Uniform(extent) => AxisExtents::uniform(count, extent),
            RowHeightKind::Estimated(extent) => AxisExtents::estimated(count, extent),
        }
    }
}

impl Default for RowHeight {
    fn default() -> Self {
        Self(RowHeightKind::Uniform(DEFAULT_ROW_HEIGHT))
    }
}

fn validate_positive_extent(extent: f64) -> Result<(), AxisGeometryError> {
    if !extent.is_finite() {
        return Err(AxisGeometryError::NonFiniteExtent);
    }
    if extent < 0.0 {
        return Err(AxisGeometryError::NegativeExtent);
    }
    if extent == 0.0 {
        return Err(AxisGeometryError::ZeroExtent);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TableStyle {
    pub(crate) header_background: Color,
    pub(crate) header_border: Color,
    pub(crate) header_border_width: f32,
    pub(crate) sort_indicator: Color,
    pub(crate) row_hover_background: Color,
    pub(crate) selection_highlight: Color,
}

impl TableStyle {
    #[must_use]
    pub fn header_background(mut self, color: Color) -> Self {
        self.header_background = color;
        self
    }

    #[must_use]
    pub fn header_border(mut self, color: Color) -> Self {
        self.header_border = color;
        self
    }

    pub fn header_border_width(mut self, width: f32) -> Result<Self, AxisGeometryError> {
        if !width.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if width < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
        self.header_border_width = width;
        Ok(self)
    }

    #[must_use]
    pub fn sort_indicator(mut self, color: Color) -> Self {
        self.sort_indicator = color;
        self
    }

    #[must_use]
    pub fn row_hover_background(mut self, color: Color) -> Self {
        self.row_hover_background = color;
        self
    }

    #[must_use]
    pub fn selection_highlight(mut self, color: Color) -> Self {
        self.selection_highlight = color;
        self
    }

    #[must_use]
    pub const fn header_background_color(self) -> Color {
        self.header_background
    }

    #[must_use]
    pub const fn header_border_color(self) -> Color {
        self.header_border
    }

    #[must_use]
    pub const fn header_border_extent(self) -> f32 {
        self.header_border_width
    }

    #[must_use]
    pub const fn sort_indicator_color(self) -> Color {
        self.sort_indicator
    }

    #[must_use]
    pub const fn row_hover_color(self) -> Color {
        self.row_hover_background
    }

    #[must_use]
    pub const fn selection_highlight_color(self) -> Color {
        self.selection_highlight
    }
}

impl Default for TableStyle {
    fn default() -> Self {
        Self {
            header_background: Color::TRANSPARENT,
            header_border: Color::rgba(0xd0, 0xd0, 0xd0, 0xff),
            header_border_width: 1.0,
            sort_indicator: Color::rgba(0x60, 0x60, 0x60, 0xff),
            row_hover_background: Color::TRANSPARENT,
            selection_highlight: Color::rgba(0x3b, 0x82, 0xf6, 0x33),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RowActionContext<RowKey> {
    pub key: RowKey,
    pub display_row: TableIndex,
    pub modifiers: Modifiers,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CellActionContext<RowKey, ColumnKey> {
    pub row_key: RowKey,
    pub column_key: ColumnKey,
    pub display_row: TableIndex,
    pub display_column: TableIndex,
    pub modifiers: Modifiers,
}

pub(crate) type RowAction<RowKey> = Arc<dyn Fn(RowActionContext<RowKey>) + Send + Sync + 'static>;
pub(crate) type CellAction<RowKey, ColumnKey> =
    Arc<dyn Fn(CellActionContext<RowKey, ColumnKey>) + Send + Sync + 'static>;

pub struct TableActions<RowKey, ColumnKey> {
    pub(crate) row: Option<RowAction<RowKey>>,
    pub(crate) cell: Option<CellAction<RowKey, ColumnKey>>,
}

pub(crate) struct TableActionCoordinator<RowKey, ColumnKey> {
    actions: Arc<RwLock<TableActions<RowKey, ColumnKey>>>,
}

impl<RowKey, ColumnKey> Clone for TableActionCoordinator<RowKey, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            actions: Arc::clone(&self.actions),
        }
    }
}

impl<RowKey, ColumnKey> TableActionCoordinator<RowKey, ColumnKey> {
    pub(crate) fn new(actions: TableActions<RowKey, ColumnKey>) -> Self {
        Self {
            actions: Arc::new(RwLock::new(actions)),
        }
    }

    pub(crate) fn replace(&self, actions: TableActions<RowKey, ColumnKey>) {
        *self.actions.write() = actions;
    }

    pub(crate) fn available(&self, row_header: bool) -> bool {
        let actions = self.actions.read();
        if row_header {
            actions.row.is_some()
        } else {
            actions.cell.is_some() || actions.row.is_some()
        }
    }

    pub(crate) fn dispatch(
        &self,
        row_key: RowKey,
        column_key: ColumnKey,
        display_row: TableIndex,
        display_column: TableIndex,
        row_header: bool,
        modifiers: Modifiers,
    ) -> bool {
        let actions = self.actions.read();
        if row_header {
            let Some(action) = actions.row.clone() else {
                return false;
            };
            drop(actions);
            action(RowActionContext {
                key: row_key,
                display_row,
                modifiers,
            });
            return true;
        }
        if let Some(action) = actions.cell.clone() {
            drop(actions);
            action(CellActionContext {
                row_key,
                column_key,
                display_row,
                display_column,
                modifiers,
            });
            return true;
        }
        let Some(action) = actions.row.clone() else {
            return false;
        };
        drop(actions);
        action(RowActionContext {
            key: row_key,
            display_row,
            modifiers,
        });
        true
    }
}

impl<RowKey, ColumnKey> Clone for TableActions<RowKey, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            row: self.row.clone(),
            cell: self.cell.clone(),
        }
    }
}

impl<RowKey, ColumnKey> Default for TableActions<RowKey, ColumnKey> {
    fn default() -> Self {
        Self {
            row: None,
            cell: None,
        }
    }
}

#[derive(Clone)]
pub struct TableRetryHandle {
    pub(crate) tokens: Arc<dyn Fn() -> Result<IntentToken, TableDataError> + Send + Sync>,
    pub(crate) invoke: Arc<dyn Fn(IntentToken) -> IntentReceipt + Send + Sync>,
}

impl TableRetryHandle {
    pub fn retry(&self) -> Result<IntentReceipt, TableDataError> {
        Ok((self.invoke)((self.tokens)()?))
    }
}

pub enum TablePlaceholderKind<'a> {
    Loading,
    Empty,
    RetryableError {
        error: &'a TableDataError,
        retry: TableRetryHandle,
    },
    PermanentError {
        error: &'a TableDataError,
    },
}

pub struct TablePlaceholderContext<'a, RowKey, ColumnKey> {
    pub display_row: TableIndex,
    pub display_column: TableIndex,
    pub row_key: Option<&'a RowKey>,
    pub column_key: Option<&'a ColumnKey>,
    pub kind: TablePlaceholderKind<'a>,
}

pub struct StaleCellContext<'a, RowKey, ColumnKey> {
    pub display_row: TableIndex,
    pub display_column: TableIndex,
    pub row_key: &'a RowKey,
    pub column_key: &'a ColumnKey,
}

pub(crate) type PlaceholderBuilder<RowKey, ColumnKey> = Arc<
    dyn for<'a> Fn(TablePlaceholderContext<'a, RowKey, ColumnKey>) -> Box<dyn AnyView>
        + Send
        + Sync,
>;
pub(crate) type StaleBuilder<RowKey, ColumnKey> = Arc<
    dyn for<'a> Fn(StaleCellContext<'a, RowKey, ColumnKey>, Box<dyn AnyView>) -> Box<dyn AnyView>
        + Send
        + Sync,
>;

pub struct TablePlaceholderBuilders<RowKey, ColumnKey> {
    pub(crate) state: PlaceholderBuilder<RowKey, ColumnKey>,
    pub(crate) stale: StaleBuilder<RowKey, ColumnKey>,
    state_is_default: bool,
    stale_is_default: bool,
}

impl<RowKey, ColumnKey> Clone for TablePlaceholderBuilders<RowKey, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            stale: Arc::clone(&self.stale),
            state_is_default: self.state_is_default,
            stale_is_default: self.stale_is_default,
        }
    }
}

impl<RowKey, ColumnKey> Default for TablePlaceholderBuilders<RowKey, ColumnKey> {
    fn default() -> Self {
        Self {
            state: Arc::new(|context| {
                let label = match context.kind {
                    TablePlaceholderKind::Loading => "Loading",
                    TablePlaceholderKind::Empty => "Empty",
                    TablePlaceholderKind::RetryableError { error, .. }
                    | TablePlaceholderKind::PermanentError { error } => error.message.as_ref(),
                };
                Box::new(TextView::new(label.to_owned())) as Box<dyn AnyView>
            }),
            stale: Arc::new(|_, content| content),
            state_is_default: true,
            stale_is_default: true,
        }
    }
}

impl<RowKey, ColumnKey> TablePlaceholderBuilders<RowKey, ColumnKey> {
    fn same_kind(&self, other: &Self) -> bool {
        self.state_is_default == other.state_is_default
            && self.stale_is_default == other.stale_is_default
    }
}

pub(crate) struct TablePlaceholderCoordinator<RowKey, ColumnKey> {
    builders: Arc<RwLock<TablePlaceholderBuilders<RowKey, ColumnKey>>>,
}

impl<RowKey, ColumnKey> Clone for TablePlaceholderCoordinator<RowKey, ColumnKey> {
    fn clone(&self) -> Self {
        Self {
            builders: Arc::clone(&self.builders),
        }
    }
}

impl<RowKey, ColumnKey> TablePlaceholderCoordinator<RowKey, ColumnKey> {
    pub(crate) fn new(builders: TablePlaceholderBuilders<RowKey, ColumnKey>) -> Self {
        Self {
            builders: Arc::new(RwLock::new(builders)),
        }
    }

    pub(crate) fn replace_from(&self, other: &Self) {
        *self.builders.write() = other.builders.read().clone();
    }

    pub(crate) fn same_kind(&self, other: &Self) -> bool {
        self.builders.read().same_kind(&other.builders.read())
    }

    pub(crate) fn build_state(
        &self,
        context: TablePlaceholderContext<'_, RowKey, ColumnKey>,
    ) -> Box<dyn AnyView> {
        let builder = Arc::clone(&self.builders.read().state);
        builder(context)
    }

    pub(crate) fn build_stale(
        &self,
        stale_context: StaleCellContext<'_, RowKey, ColumnKey>,
        cell_content: Box<dyn AnyView>,
    ) -> Box<dyn AnyView> {
        let builder = Arc::clone(&self.builders.read().stale);
        builder(stale_context, cell_content)
    }
}

type IntentTokenFactory = Arc<dyn Fn() -> Result<IntentToken, TableDataError> + Send + Sync>;

pub(crate) struct IntentTokenCoordinator {
    source: Arc<RwLock<IntentTokenFactory>>,
    callback: IntentTokenFactory,
}

impl IntentTokenCoordinator {
    pub(crate) fn new(source: IntentTokenFactory) -> Self {
        let source = Arc::new(RwLock::new(source));
        let dispatch = Arc::clone(&source);
        let callback: IntentTokenFactory = Arc::new(move || {
            let current = Arc::clone(&dispatch.read());
            current()
        });
        Self { source, callback }
    }

    pub(crate) fn replace(&self, source: IntentTokenFactory) {
        *self.source.write() = source;
    }

    pub(crate) fn callback(&self) -> IntentTokenFactory {
        Arc::clone(&self.callback)
    }
}

pub struct Table<CellInput: Send + Sync + 'static, RowKey: TableKey, ColumnKey: TableKey> {
    pub(crate) data: Arc<dyn TableDataSource<CellInput, RowKey, ColumnKey>>,
    pub(crate) columns: Arc<dyn TableColumnSource<CellInput, ColumnKey>>,
    pub(crate) selection: Option<Arc<TableSelectionController<RowKey>>>,
    pub(crate) row_height: RowHeight,
    pub(crate) frozen_columns: TableIndex,
    pub(crate) header_height: f64,
    pub(crate) header_body_gap: f64,
    pub(crate) style: TableStyle,
    pub(crate) physics: ScrollPhysics,
    pub(crate) scrollbar_visibility: ScrollbarVisibility,
    pub(crate) realization_budget: RealizationBudget,
    pub(crate) actions: TableActions<RowKey, ColumnKey>,
    pub(crate) placeholders: TablePlaceholderBuilders<RowKey, ColumnKey>,
    pub(crate) intent_tokens: Arc<dyn Fn() -> Result<IntentToken, TableDataError> + Send + Sync>,
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) diagnostics_probe: Option<crate::testing::TableDiagnosticsProbe>,
}

impl<CellInput, RowKey, ColumnKey> Table<CellInput, RowKey, ColumnKey>
where
    CellInput: Send + Sync + 'static,
    RowKey: TableKey,
    ColumnKey: TableKey,
{
    #[must_use]
    pub fn new(
        data: Arc<dyn TableDataSource<CellInput, RowKey, ColumnKey>>,
        columns: Arc<dyn TableColumnSource<CellInput, ColumnKey>>,
    ) -> Self {
        Self {
            data,
            columns,
            selection: None,
            row_height: RowHeight::default(),
            frozen_columns: TableIndex::ZERO,
            header_height: DEFAULT_HEADER_HEIGHT,
            header_body_gap: 0.0,
            style: TableStyle::default(),
            physics: ScrollPhysics::default(),
            scrollbar_visibility: ScrollbarVisibility::Auto,
            realization_budget: RealizationBudget::default(),
            actions: TableActions::default(),
            placeholders: TablePlaceholderBuilders::default(),
            intent_tokens: Arc::new(IntentToken::fresh),
            #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
            diagnostics_probe: None,
        }
    }

    #[must_use]
    pub fn row_height(mut self, row_height: RowHeight) -> Self {
        self.row_height = row_height;
        self
    }

    /// Set the per-frame resource authorization shared by both body bands,
    /// header realization, and predicted source projection.
    #[must_use]
    pub fn realization_budget(mut self, budget: RealizationBudget) -> Self {
        self.realization_budget = budget;
        self
    }

    #[must_use]
    pub fn frozen_columns(mut self, frozen_columns: TableIndex) -> Self {
        self.frozen_columns = frozen_columns;
        self
    }

    pub fn header_height(mut self, header_height: f64) -> Result<Self, AxisGeometryError> {
        validate_positive_extent(header_height)?;
        self.header_height = header_height;
        Ok(self)
    }

    pub fn header_body_gap(mut self, gap: f64) -> Result<Self, AxisGeometryError> {
        if !gap.is_finite() {
            return Err(AxisGeometryError::NonFiniteExtent);
        }
        if gap < 0.0 {
            return Err(AxisGeometryError::NegativeExtent);
        }
        self.header_body_gap = gap;
        Ok(self)
    }

    #[must_use]
    pub fn style(mut self, style: TableStyle) -> Self {
        self.style = style;
        self
    }

    #[must_use]
    pub fn physics(mut self, physics: ScrollPhysics) -> Self {
        self.physics = physics;
        self
    }

    #[must_use]
    pub fn scrollbar_visibility(mut self, visibility: ScrollbarVisibility) -> Self {
        self.scrollbar_visibility = visibility;
        self
    }

    #[must_use]
    pub fn selection_controller(
        mut self,
        selection: Arc<TableSelectionController<RowKey>>,
    ) -> Self {
        self.selection = Some(selection);
        self
    }

    #[must_use]
    pub fn on_row_activate(
        mut self,
        action: impl Fn(RowActionContext<RowKey>) + Send + Sync + 'static,
    ) -> Self {
        self.actions.row = Some(Arc::new(action));
        self
    }

    #[must_use]
    pub fn on_cell_activate(
        mut self,
        action: impl Fn(CellActionContext<RowKey, ColumnKey>) + Send + Sync + 'static,
    ) -> Self {
        self.actions.cell = Some(Arc::new(action));
        self
    }

    #[must_use]
    pub fn placeholder_builder(
        mut self,
        builder: impl for<'a> Fn(TablePlaceholderContext<'a, RowKey, ColumnKey>) -> Box<dyn AnyView>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.placeholders.state = Arc::new(builder);
        self.placeholders.state_is_default = false;
        self
    }

    #[must_use]
    pub fn stale_cell_builder(
        mut self,
        builder: impl for<'a> Fn(
            StaleCellContext<'a, RowKey, ColumnKey>,
            Box<dyn AnyView>,
        ) -> Box<dyn AnyView>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        self.placeholders.stale = Arc::new(builder);
        self.placeholders.stale_is_default = false;
        self
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn with_intent_tokens(mut self, tokens: crate::testing::DeterministicIntentTokens) -> Self {
        self.intent_tokens = Arc::new(move || tokens.fresh());
        self
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn with_diagnostics_probe(mut self, probe: crate::testing::TableDiagnosticsProbe) -> Self {
        self.diagnostics_probe = Some(probe);
        self
    }
}
