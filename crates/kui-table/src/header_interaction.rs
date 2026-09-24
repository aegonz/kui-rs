//! Table-owned stable-key header operation state.
//!
//! Header elements expose retained hit candidates and render transient
//! indicators, but never own source state or pointer sessions. This module is
//! the sole coordinator for sort, resize, and reorder. Every lookup is either
//! at one retained coordinate or through the source's inverse stable-key
//! index; no operation scans the logical column universe.

use std::marker::PhantomData;
use std::sync::Arc;

use kui::composites::{CellVicinity, TableIndex};
use kui::input::Modifiers;
use kui::layout::Rect;

use crate::selection::{CellSelection, SelectionRevisions};
use crate::source::{
    ColumnCapabilities, ColumnLayoutSnapshot, ColumnResizeBounds, CommittedSort, IntentReceipt,
    IntentToken, ReorderRequest, ResizeRequest, SortDescriptor, SortDirection, SortRequest,
    TableColumnSnapshot, TableDataError, TableErrorKind, TableKey, TableLoadState,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HeaderSegment {
    Frozen,
    Scrolling,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct HeaderOperationTarget<ColumnKey: TableKey> {
    pub(crate) key: ColumnKey,
    pub(crate) global_column: TableIndex,
    pub(crate) segment: HeaderSegment,
    pub(crate) capabilities: ColumnCapabilities,
    pub(crate) bounds: Rect,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeaderPin<ColumnKey: TableKey> {
    pub(crate) key: ColumnKey,
    pub(crate) segment: HeaderSegment,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum HeaderDropIndicator {
    Set { segment: HeaderSegment, x: f32 },
    Clear { segment: HeaderSegment },
}

#[derive(Clone, Debug)]
pub(crate) struct PendingResizePreview<ColumnKey: TableKey> {
    pub(crate) token: Option<IntentToken>,
    pub(crate) key: ColumnKey,
    pub(crate) observed_index: TableIndex,
    pub(crate) segment: HeaderSegment,
    pub(crate) base_schema_revision: u64,
    pub(crate) base_metrics_revision: u64,
    pub(crate) resize_bounds: ColumnResizeBounds,
    pub(crate) width: f64,
    pub(crate) layout: ColumnLayoutSnapshot,
}

pub(crate) struct HeaderInteractionEffects<ColumnKey: TableKey> {
    pub(crate) pin: Option<HeaderPin<ColumnKey>>,
    pub(crate) unpin: Option<HeaderPin<ColumnKey>>,
    pub(crate) drop_indicator: Option<HeaderDropIndicator>,
    pub(crate) acquire_capture: bool,
    pub(crate) release_capture: bool,
    pub(crate) geometry_changed: bool,
    pub(crate) error: Option<TableDataError>,
}

impl<ColumnKey: TableKey> Default for HeaderInteractionEffects<ColumnKey> {
    fn default() -> Self {
        Self {
            pin: None,
            unpin: None,
            drop_indicator: None,
            acquire_capture: false,
            release_capture: false,
            geometry_changed: false,
            error: None,
        }
    }
}

pub(crate) struct HeaderResizeSession<ColumnKey: TableKey> {
    preview: PendingResizePreview<ColumnKey>,
    committed_layout: ColumnLayoutSnapshot,
    start_pointer_x: f32,
    committed_width: f64,
    observed_order_revision: u64,
}

#[derive(Clone)]
struct ReorderDrop<ColumnKey: TableKey> {
    before: Option<ColumnKey>,
}

pub(crate) struct HeaderReorderSession<ColumnKey: TableKey> {
    key: ColumnKey,
    observed_index: TableIndex,
    segment: HeaderSegment,
    observed_schema_revision: u64,
    observed_order_revision: u64,
    start_pointer_x: f32,
    drop: Option<ReorderDrop<ColumnKey>>,
}

/// Compact press-time selection state retained by the one Table interaction
/// coordinator. The baseline is already normalized; drag updates derive one
/// replacement rectangle from it and never accumulate intermediate cells.
#[derive(Clone, Debug)]
pub(crate) struct SelectionPointerState {
    pub(crate) revisions: SelectionRevisions,
    pub(crate) pressed: CellVicinity,
    pub(crate) anchor: CellVicinity,
    pub(crate) latest: CellVicinity,
    pub(crate) modifiers: Modifiers,
    pub(crate) row_header: bool,
    pub(crate) baseline: CellSelection,
}

/// The one Table interaction coordinator.
///
/// An accepted resize preview lives inside the idle/reorder variants after
/// pointer capture and the header pin have been released. It is therefore
/// still one coordinator and one globally bounded preview, not a second
/// session owner.
pub(crate) enum TableInteraction<RowKey: TableKey, ColumnKey: TableKey> {
    Idle {
        awaiting_resize: Option<PendingResizePreview<ColumnKey>>,
        marker: PhantomData<fn() -> (RowKey, ColumnKey)>,
    },
    Resizing {
        session: HeaderResizeSession<ColumnKey>,
        marker: PhantomData<fn() -> RowKey>,
    },
    Reordering {
        session: HeaderReorderSession<ColumnKey>,
        awaiting_resize: Option<PendingResizePreview<ColumnKey>>,
        marker: PhantomData<fn() -> RowKey>,
    },
    BodyPress {
        state: SelectionPointerState,
        marker: PhantomData<fn() -> (RowKey, ColumnKey)>,
    },
    SelectionDrag {
        state: SelectionPointerState,
        marker: PhantomData<fn() -> (RowKey, ColumnKey)>,
    },
}

#[derive(Clone, Copy)]
enum RequiredCapability {
    Sort,
    Resize(ColumnResizeBounds),
    Reorder,
    Ready,
}

pub(crate) fn sort_request<CellInput, ColumnKey>(
    target: &HeaderOperationTarget<ColumnKey>,
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    committed: &CommittedSort<ColumnKey>,
    fresh_token: &dyn Fn() -> Result<IntentToken, TableDataError>,
) -> Result<Option<SortRequest<ColumnKey>>, TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    if !target.capabilities.sortable {
        return Ok(None);
    }
    validate_at(
        snapshot,
        &target.key,
        target.global_column,
        RequiredCapability::Sort,
    )?;
    let next = match committed.direction_for(&target.key) {
        None => Some(SortDirection::Ascending),
        Some(SortDirection::Ascending) => Some(SortDirection::Descending),
        Some(SortDirection::Descending) => None,
    };
    let token = fresh_token()?;
    let descriptors = next.map_or_else(
        || Arc::from([]),
        |direction| {
            Arc::from([SortDescriptor {
                column: target.key.clone(),
                direction,
            }])
        },
    );
    Ok(Some(SortRequest { token, descriptors }))
}

impl<RowKey: TableKey, ColumnKey: TableKey> TableInteraction<RowKey, ColumnKey> {
    pub(crate) const fn idle() -> Self {
        Self::Idle {
            awaiting_resize: None,
            marker: PhantomData,
        }
    }

    fn idle_with(awaiting_resize: Option<PendingResizePreview<ColumnKey>>) -> Self {
        Self::Idle {
            awaiting_resize,
            marker: PhantomData,
        }
    }

    pub(crate) const fn is_idle(&self) -> bool {
        matches!(self, Self::Idle { .. })
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) const fn has_header_interaction(&self) -> bool {
        matches!(self, Self::Resizing { .. } | Self::Reordering { .. })
    }

    pub(crate) const fn has_selection_interaction(&self) -> bool {
        matches!(self, Self::BodyPress { .. } | Self::SelectionDrag { .. })
    }

    pub(crate) const fn reorder_segment(&self) -> Option<HeaderSegment> {
        match self {
            Self::Reordering { session, .. } => Some(session.segment),
            Self::Idle { .. }
            | Self::Resizing { .. }
            | Self::BodyPress { .. }
            | Self::SelectionDrag { .. } => None,
        }
    }

    pub(crate) fn resize_preview(&self) -> Option<&PendingResizePreview<ColumnKey>> {
        match self {
            Self::Idle {
                awaiting_resize, ..
            }
            | Self::Reordering {
                awaiting_resize, ..
            } => awaiting_resize.as_ref(),
            Self::Resizing { session, .. } => Some(&session.preview),
            Self::BodyPress { .. } | Self::SelectionDrag { .. } => None,
        }
    }

    pub(crate) fn cancel_all(&mut self) -> HeaderInteractionEffects<ColumnKey> {
        let previous = std::mem::replace(self, Self::idle());
        cancel_previous(previous, false)
    }

    pub(crate) fn cancel_selection(&mut self) -> HeaderInteractionEffects<ColumnKey> {
        let previous = std::mem::replace(self, Self::idle());
        match previous {
            Self::BodyPress { .. } | Self::SelectionDrag { .. } => HeaderInteractionEffects {
                release_capture: true,
                ..HeaderInteractionEffects::default()
            },
            other => {
                *self = other;
                HeaderInteractionEffects::default()
            }
        }
    }

    /// Starts the body interaction from the idle coordinator state.
    ///
    /// A still-awaiting resize preview is superseded by the new pointer
    /// interaction, matching the existing header-drag ownership rule.
    pub(crate) fn begin_body_press(
        &mut self,
        state: SelectionPointerState,
    ) -> Option<HeaderInteractionEffects<ColumnKey>> {
        let previous = std::mem::replace(self, Self::idle());
        let Self::Idle {
            awaiting_resize, ..
        } = previous
        else {
            *self = previous;
            return None;
        };
        *self = Self::BodyPress {
            state,
            marker: PhantomData,
        };
        Some(HeaderInteractionEffects {
            geometry_changed: awaiting_resize.is_some(),
            ..HeaderInteractionEffects::default()
        })
    }

    /// Consumes the exact logical target established on Press. A structural
    /// revision change invalidates the pending activation instead of
    /// re-hit-testing the release point or fabricating a new identity.
    pub(crate) fn finish_body_tap(
        &mut self,
        revisions: SelectionRevisions,
    ) -> Option<SelectionPointerState> {
        let previous = std::mem::replace(self, Self::idle());
        let Self::BodyPress { state, .. } = previous else {
            *self = previous;
            return None;
        };
        (state.revisions == revisions).then_some(state)
    }

    pub(crate) fn begin_selection_drag(
        &mut self,
        revisions: SelectionRevisions,
    ) -> Option<SelectionPointerState> {
        let previous = std::mem::replace(self, Self::idle());
        let Self::BodyPress { state, .. } = previous else {
            *self = previous;
            return None;
        };
        if state.revisions != revisions {
            return None;
        }
        let result = state.clone();
        *self = Self::SelectionDrag {
            state,
            marker: PhantomData,
        };
        Some(result)
    }

    pub(crate) fn update_selection_drag(
        &mut self,
        latest: CellVicinity,
        revisions: SelectionRevisions,
    ) -> Option<SelectionPointerState> {
        let Self::SelectionDrag { state, .. } = self else {
            return None;
        };
        if state.revisions != revisions {
            let _ = self.cancel_selection();
            return None;
        }
        state.latest = latest;
        Some(state.clone())
    }

    pub(crate) fn begin_resize<CellInput>(
        &mut self,
        target: HeaderOperationTarget<ColumnKey>,
        pointer_x: f32,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        committed_layout: ColumnLayoutSnapshot,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let Some(resize_bounds) = target.capabilities.resize_bounds else {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize target is no longer actionable",
            ));
        };
        if !pointer_x.is_finite() {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize target is no longer actionable",
            ));
        }
        validate_at(
            snapshot,
            &target.key,
            target.global_column,
            RequiredCapability::Resize(resize_bounds),
        )?;
        validate_layout_pair(snapshot, &committed_layout)?;
        let committed_width = committed_layout
            .metrics
            .extent_at(target.global_column)
            .map_err(geometry_error)?;
        let revisions = snapshot.revisions();
        let preview = PendingResizePreview {
            token: None,
            key: target.key.clone(),
            observed_index: target.global_column,
            segment: target.segment,
            base_schema_revision: revisions.schema,
            base_metrics_revision: revisions.metrics,
            resize_bounds,
            width: committed_width,
            layout: committed_layout.clone(),
        };
        let previous = std::mem::replace(self, Self::idle());
        let mut effects = cancel_previous(previous, false);
        effects.acquire_capture = true;
        effects.pin = Some(HeaderPin {
            key: target.key,
            segment: target.segment,
        });
        *self = Self::Resizing {
            session: HeaderResizeSession {
                preview,
                committed_layout,
                start_pointer_x: pointer_x,
                committed_width,
                observed_order_revision: revisions.order,
            },
            marker: PhantomData,
        };
        Ok(effects)
    }

    pub(crate) fn update_resize<CellInput>(
        &mut self,
        pointer_x: f32,
        committed_layout: &ColumnLayoutSnapshot,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let Self::Resizing { session, .. } = self else {
            return Ok(HeaderInteractionEffects::default());
        };
        if !pointer_x.is_finite() {
            return Ok(self.cancel_with_error(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize pointer position is not finite",
            )));
        }
        let revisions = snapshot.revisions();
        if revisions.schema != session.preview.base_schema_revision {
            return Ok(self.cancel_with_error(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize schema changed during the interaction",
            )));
        }
        let index = match resolve_session_index(
            snapshot,
            &session.preview.key,
            session.preview.observed_index,
            session.observed_order_revision,
            session.preview.segment,
            split,
            RequiredCapability::Resize(session.preview.resize_bounds),
        ) {
            Ok(index) => index,
            Err(error) => return Ok(self.cancel_with_error(error)),
        };
        let requested = session
            .preview
            .resize_bounds
            .clamp(session.committed_width + f64::from(pointer_x - session.start_pointer_x))?;
        let layout = snapshot.layout_for_resize_preview(
            committed_layout.constraint_width,
            &session.preview.key,
            index,
            requested,
        )?;
        validate_layout_pair(snapshot, &layout)?;
        let width = layout.metrics.extent_at(index).map_err(geometry_error)?;
        let changed = session.preview.observed_index != index
            || session.preview.width.to_bits() != width.to_bits()
            || !session.preview.layout.metrics.same_state(&layout.metrics);
        session.preview.observed_index = index;
        session.preview.width = width;
        session.preview.layout = layout;
        session.committed_layout = committed_layout.clone();
        session.observed_order_revision = revisions.order;
        Ok(HeaderInteractionEffects {
            geometry_changed: changed,
            ..HeaderInteractionEffects::default()
        })
    }

    pub(crate) fn finish_resize<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        fresh_token: &dyn Fn() -> Result<IntentToken, TableDataError>,
        dispatch: impl FnOnce(ResizeRequest<ColumnKey>) -> IntentReceipt,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let previous = std::mem::replace(self, Self::idle());
        let Self::Resizing { mut session, .. } = previous else {
            *self = previous;
            return Ok(HeaderInteractionEffects::default());
        };
        let mut effects = end_effects(&session.preview.key, session.preview.segment);
        let revisions = snapshot.revisions();
        if revisions.schema != session.preview.base_schema_revision {
            effects.geometry_changed = true;
            effects.error = Some(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize schema changed before commit",
            ));
            return Ok(effects);
        }
        let index = match resolve_session_index(
            snapshot,
            &session.preview.key,
            session.preview.observed_index,
            session.observed_order_revision,
            session.preview.segment,
            split,
            RequiredCapability::Resize(session.preview.resize_bounds),
        ) {
            Ok(index) => index,
            Err(error) => {
                effects.geometry_changed = true;
                effects.error = Some(error);
                return Ok(effects);
            }
        };
        if index != session.preview.observed_index {
            let layout = snapshot.layout_for_resize_preview(
                session.committed_layout.constraint_width,
                &session.preview.key,
                index,
                session.preview.width,
            )?;
            validate_layout_pair(snapshot, &layout)?;
            session.preview.observed_index = index;
            session.preview.width = layout.metrics.extent_at(index).map_err(geometry_error)?;
            session.preview.layout = layout;
        }
        if session.preview.width.to_bits() == session.committed_width.to_bits() {
            effects.geometry_changed = true;
            return Ok(effects);
        }
        let token = match fresh_token() {
            Ok(token) => token,
            Err(error) => {
                effects.geometry_changed = true;
                effects.error = Some(error);
                return Ok(effects);
            }
        };
        let request = ResizeRequest {
            token,
            column: session.preview.key.clone(),
            width: session.preview.width,
        };
        let receipt = dispatch(request);
        if receipt.token() != token {
            effects.geometry_changed = true;
            effects.error = Some(TableDataError::invalid(
                "resize source returned a receipt for a different token",
            ));
            return Ok(effects);
        }
        match receipt {
            IntentReceipt::Accepted { .. } => {
                session.preview.token = Some(token);
                session.preview.base_schema_revision = revisions.schema;
                session.preview.base_metrics_revision = revisions.metrics;
                *self = Self::idle_with(Some(session.preview));
            }
            IntentReceipt::Rejected { .. } | IntentReceipt::Superseded { .. } => {
                effects.geometry_changed = true;
            }
        }
        Ok(effects)
    }

    pub(crate) fn begin_reorder<CellInput>(
        &mut self,
        target: HeaderOperationTarget<ColumnKey>,
        pointer_x: f32,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        if !pointer_x.is_finite() || !target.capabilities.reorderable {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "reorder target is no longer actionable",
            ));
        }
        validate_at(
            snapshot,
            &target.key,
            target.global_column,
            RequiredCapability::Reorder,
        )?;
        let revisions = snapshot.revisions();
        let previous = std::mem::replace(self, Self::idle());
        // Starting any new header drag supersedes an unacknowledged resize
        // preview. This keeps the one-preview bound explicit and prevents a
        // metrics acknowledgement drained during reorder from being lost.
        let mut effects = cancel_previous(previous, false);
        effects.acquire_capture = true;
        effects.pin = Some(HeaderPin {
            key: target.key.clone(),
            segment: target.segment,
        });
        *self = Self::Reordering {
            session: HeaderReorderSession {
                key: target.key,
                observed_index: target.global_column,
                segment: target.segment,
                observed_schema_revision: revisions.schema,
                observed_order_revision: revisions.order,
                start_pointer_x: pointer_x,
                drop: None,
            },
            awaiting_resize: None,
            marker: PhantomData,
        };
        Ok(effects)
    }

    pub(crate) fn update_reorder<CellInput>(
        &mut self,
        pointer_x: f32,
        target: &HeaderOperationTarget<ColumnKey>,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let Self::Reordering { session, .. } = self else {
            return Ok(HeaderInteractionEffects::default());
        };
        let clear = || HeaderInteractionEffects {
            drop_indicator: Some(HeaderDropIndicator::Clear {
                segment: session.segment,
            }),
            ..HeaderInteractionEffects::default()
        };
        if !pointer_x.is_finite() || target.segment != session.segment {
            session.drop = None;
            return Ok(clear());
        }
        validate_at(
            snapshot,
            &target.key,
            target.global_column,
            RequiredCapability::Ready,
        )?;
        let count = snapshot.column_count();
        let split = split.min(count);
        let boundary = if pointer_x < target.bounds.left() + target.bounds.width() / 2.0 {
            target.global_column
        } else {
            target
                .global_column
                .checked_add(1)
                .map_err(geometry_error)?
        };
        if !boundary_is_legal(session.segment, boundary, split, count) {
            session.drop = None;
            return Ok(clear());
        }
        let before = if boundary < count {
            match snapshot.column_key(boundary) {
                TableLoadState::Ready(key) => Some(key),
                TableLoadState::Loading
                | TableLoadState::Stale(_)
                | TableLoadState::Empty
                | TableLoadState::Error(_) => {
                    session.drop = None;
                    return Ok(clear());
                }
            }
        } else {
            None
        };
        let indicator_x = if boundary == target.global_column {
            target.bounds.left()
        } else {
            target.bounds.right()
        };
        session.drop = Some(ReorderDrop { before });
        let _movement_from_press = pointer_x - session.start_pointer_x;
        Ok(HeaderInteractionEffects {
            drop_indicator: Some(HeaderDropIndicator::Set {
                segment: session.segment,
                x: indicator_x,
            }),
            ..HeaderInteractionEffects::default()
        })
    }

    pub(crate) fn clear_reorder_drop(&mut self) -> HeaderInteractionEffects<ColumnKey> {
        let Self::Reordering { session, .. } = self else {
            return HeaderInteractionEffects::default();
        };
        if session.drop.take().is_none() {
            return HeaderInteractionEffects::default();
        }
        HeaderInteractionEffects {
            drop_indicator: Some(HeaderDropIndicator::Clear {
                segment: session.segment,
            }),
            ..HeaderInteractionEffects::default()
        }
    }

    pub(crate) fn reorder_click_sort_request<CellInput>(
        &self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        committed: &CommittedSort<ColumnKey>,
        fresh_token: &dyn Fn() -> Result<IntentToken, TableDataError>,
    ) -> Result<Option<SortRequest<ColumnKey>>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let Self::Reordering { session, .. } = self else {
            return Ok(None);
        };
        let index = resolve_session_index(
            snapshot,
            &session.key,
            session.observed_index,
            session.observed_order_revision,
            session.segment,
            split,
            RequiredCapability::Sort,
        )?;
        let capabilities = match snapshot.descriptor(index) {
            TableLoadState::Ready(descriptor) if descriptor.key() == &session.key => {
                descriptor.capabilities()
            }
            _ => {
                return Err(TableDataError::new(
                    TableErrorKind::StaleIntent,
                    "clicked column descriptor is no longer ready",
                ));
            }
        };
        sort_request(
            &HeaderOperationTarget {
                key: session.key.clone(),
                global_column: index,
                segment: session.segment,
                capabilities,
                bounds: Rect::ZERO,
            },
            snapshot,
            committed,
            fresh_token,
        )
    }

    pub(crate) fn finish_reorder<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        fresh_token: &dyn Fn() -> Result<IntentToken, TableDataError>,
        dispatch: impl FnOnce(ReorderRequest<ColumnKey>) -> IntentReceipt,
    ) -> HeaderInteractionEffects<ColumnKey>
    where
        CellInput: Send + Sync + 'static,
    {
        let previous = std::mem::replace(self, Self::idle());
        let Self::Reordering {
            mut session,
            awaiting_resize,
            ..
        } = previous
        else {
            *self = previous;
            return HeaderInteractionEffects::default();
        };
        let mut effects = end_effects(&session.key, session.segment);
        effects.drop_indicator = Some(HeaderDropIndicator::Clear {
            segment: session.segment,
        });
        *self = Self::idle_with(awaiting_resize);
        if snapshot.revisions().schema != session.observed_schema_revision {
            effects.error = Some(TableDataError::new(
                TableErrorKind::StaleIntent,
                "reorder schema changed before commit",
            ));
            return effects;
        }
        session.observed_index = match resolve_session_index(
            snapshot,
            &session.key,
            session.observed_index,
            session.observed_order_revision,
            session.segment,
            split,
            RequiredCapability::Reorder,
        ) {
            Ok(index) => index,
            Err(error) => {
                effects.error = Some(error);
                return effects;
            }
        };
        let Some(drop) = session.drop else {
            return effects;
        };
        let count = snapshot.column_count();
        let split = split.min(count);
        let boundary = match drop.before.as_ref() {
            Some(before) => match snapshot.display_index_of(before) {
                Some(index) => {
                    if let Err(error) =
                        validate_at(snapshot, before, index, RequiredCapability::Ready)
                    {
                        effects.error = Some(error);
                        return effects;
                    }
                    index
                }
                None => return effects,
            },
            None => count,
        };
        if !boundary_is_legal(session.segment, boundary, split, count) {
            return effects;
        }
        let immediate_after = session.observed_index.checked_add(1).ok();
        if boundary == session.observed_index || immediate_after == Some(boundary) {
            return effects;
        }
        let token = match fresh_token() {
            Ok(token) => token,
            Err(error) => {
                effects.error = Some(error);
                return effects;
            }
        };
        let request = ReorderRequest {
            token,
            column: session.key,
            before: drop.before,
        };
        let receipt = dispatch(request);
        if receipt.token() != token {
            effects.error = Some(TableDataError::invalid(
                "reorder source returned a receipt for a different token",
            ));
        }
        effects
    }

    pub(crate) fn observe_columns<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        committed_layout: &ColumnLayoutSnapshot,
        relevant_metrics: bool,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let previous = std::mem::replace(self, Self::idle());
        match previous {
            Self::Idle {
                awaiting_resize: None,
                ..
            } => Ok(HeaderInteractionEffects::default()),
            Self::Idle {
                awaiting_resize: Some(preview),
                ..
            } => self.observe_awaiting_resize(
                snapshot,
                split,
                committed_layout,
                relevant_metrics,
                preview,
            ),
            Self::Resizing { session, .. } => self.observe_active_resize(
                snapshot,
                split,
                committed_layout,
                relevant_metrics,
                session,
            ),
            Self::Reordering {
                session,
                awaiting_resize,
                ..
            } => Ok(self.observe_active_reorder(snapshot, split, session, awaiting_resize)),
            Self::BodyPress { state, .. } => {
                Ok(self.observe_selection_columns(snapshot, state, false))
            }
            Self::SelectionDrag { state, .. } => {
                Ok(self.observe_selection_columns(snapshot, state, true))
            }
        }
    }

    fn observe_selection_columns<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        state: SelectionPointerState,
        dragging: bool,
    ) -> HeaderInteractionEffects<ColumnKey>
    where
        CellInput: Send + Sync + 'static,
    {
        let revisions = snapshot.revisions();
        if revisions.order != state.revisions.column_order
            || revisions.schema != state.revisions.column_schema
        {
            return HeaderInteractionEffects {
                release_capture: true,
                ..HeaderInteractionEffects::default()
            };
        }
        *self = if dragging {
            Self::SelectionDrag {
                state,
                marker: PhantomData,
            }
        } else {
            Self::BodyPress {
                state,
                marker: PhantomData,
            }
        };
        HeaderInteractionEffects::default()
    }

    fn observe_awaiting_resize<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        committed_layout: &ColumnLayoutSnapshot,
        relevant_metrics: bool,
        mut preview: PendingResizePreview<ColumnKey>,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let mut effects = HeaderInteractionEffects::default();
        let revisions = snapshot.revisions();
        if revisions.schema != preview.base_schema_revision {
            effects.geometry_changed = true;
            return Ok(effects);
        }
        let index = match resolve_current_index(
            snapshot,
            &preview.key,
            preview.observed_index,
            preview.layout.revisions.order,
            preview.segment,
            split,
            RequiredCapability::Resize(preview.resize_bounds),
        ) {
            Ok(index) => index,
            Err(error) => {
                effects.geometry_changed = true;
                effects.error = Some(error);
                return Ok(effects);
            }
        };
        if relevant_metrics && revisions.metrics != preview.base_metrics_revision {
            // The first later metrics publication relevant to this key
            // resolves the intent, whether it committed the requested width
            // or selected another source-owned width.
            effects.geometry_changed = true;
            return Ok(effects);
        }
        if index != preview.observed_index
            || revisions.order != preview.layout.revisions.order
            || revisions.metrics != preview.layout.revisions.metrics
        {
            let layout = snapshot.layout_for_resize_preview(
                committed_layout.constraint_width,
                &preview.key,
                index,
                preview.width,
            )?;
            validate_layout_pair(snapshot, &layout)?;
            preview.observed_index = index;
            preview.width = layout.metrics.extent_at(index).map_err(geometry_error)?;
            preview.layout = layout;
            effects.geometry_changed = true;
        }
        *self = Self::idle_with(Some(preview));
        Ok(effects)
    }

    fn observe_active_resize<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        committed_layout: &ColumnLayoutSnapshot,
        relevant_metrics: bool,
        mut session: HeaderResizeSession<ColumnKey>,
    ) -> Result<HeaderInteractionEffects<ColumnKey>, TableDataError>
    where
        CellInput: Send + Sync + 'static,
    {
        let revisions = snapshot.revisions();
        if revisions.schema != session.preview.base_schema_revision {
            let mut effects = end_effects(&session.preview.key, session.preview.segment);
            effects.geometry_changed = true;
            effects.error = Some(TableDataError::new(
                TableErrorKind::StaleIntent,
                "resize schema changed during the interaction",
            ));
            return Ok(effects);
        }
        let index = match resolve_session_index(
            snapshot,
            &session.preview.key,
            session.preview.observed_index,
            session.observed_order_revision,
            session.preview.segment,
            split,
            RequiredCapability::Resize(session.preview.resize_bounds),
        ) {
            Ok(index) => index,
            Err(error) => {
                let mut effects = end_effects(&session.preview.key, session.preview.segment);
                effects.geometry_changed = true;
                effects.error = Some(error);
                return Ok(effects);
            }
        };
        let changed = index != session.preview.observed_index
            || revisions.order != session.observed_order_revision
            || relevant_metrics && revisions.metrics != session.preview.base_metrics_revision;
        if changed {
            if relevant_metrics && revisions.metrics != session.preview.base_metrics_revision {
                validate_layout_pair(snapshot, committed_layout)?;
                session.committed_width = committed_layout
                    .metrics
                    .extent_at(index)
                    .map_err(geometry_error)?;
                session.preview.base_metrics_revision = revisions.metrics;
            }
            let layout = snapshot.layout_for_resize_preview(
                committed_layout.constraint_width,
                &session.preview.key,
                index,
                session.preview.width,
            )?;
            validate_layout_pair(snapshot, &layout)?;
            session.preview.observed_index = index;
            session.preview.width = layout.metrics.extent_at(index).map_err(geometry_error)?;
            session.preview.layout = layout;
            session.committed_layout = committed_layout.clone();
            session.observed_order_revision = revisions.order;
        }
        *self = Self::Resizing {
            session,
            marker: PhantomData,
        };
        Ok(HeaderInteractionEffects {
            geometry_changed: changed,
            ..HeaderInteractionEffects::default()
        })
    }

    fn observe_active_reorder<CellInput>(
        &mut self,
        snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
        split: TableIndex,
        mut session: HeaderReorderSession<ColumnKey>,
        awaiting_resize: Option<PendingResizePreview<ColumnKey>>,
    ) -> HeaderInteractionEffects<ColumnKey>
    where
        CellInput: Send + Sync + 'static,
    {
        let revisions = snapshot.revisions();
        if revisions.schema != session.observed_schema_revision {
            let mut effects = end_effects(&session.key, session.segment);
            effects.drop_indicator = Some(HeaderDropIndicator::Clear {
                segment: session.segment,
            });
            effects.error = Some(TableDataError::new(
                TableErrorKind::StaleIntent,
                "reorder schema changed during the interaction",
            ));
            effects.geometry_changed = awaiting_resize.is_some();
            return effects;
        }
        let index = match resolve_session_index(
            snapshot,
            &session.key,
            session.observed_index,
            session.observed_order_revision,
            session.segment,
            split,
            RequiredCapability::Reorder,
        ) {
            Ok(index) => index,
            Err(error) => {
                let mut effects = end_effects(&session.key, session.segment);
                effects.drop_indicator = Some(HeaderDropIndicator::Clear {
                    segment: session.segment,
                });
                effects.error = Some(error);
                effects.geometry_changed = awaiting_resize.is_some();
                return effects;
            }
        };
        let order_changed = revisions.order != session.observed_order_revision;
        let segment = session.segment;
        session.observed_index = index;
        session.observed_order_revision = revisions.order;
        if order_changed {
            session.drop = None;
        }
        *self = Self::Reordering {
            session,
            awaiting_resize,
            marker: PhantomData,
        };
        HeaderInteractionEffects {
            drop_indicator: order_changed.then_some(HeaderDropIndicator::Clear { segment }),
            ..HeaderInteractionEffects::default()
        }
    }

    fn cancel_with_error(&mut self, error: TableDataError) -> HeaderInteractionEffects<ColumnKey> {
        let mut effects = self.cancel_all();
        effects.error = Some(error);
        effects
    }
}

fn cancel_previous<RowKey: TableKey, ColumnKey: TableKey>(
    previous: TableInteraction<RowKey, ColumnKey>,
    preserve_awaiting: bool,
) -> HeaderInteractionEffects<ColumnKey> {
    match previous {
        TableInteraction::Idle {
            awaiting_resize, ..
        } => HeaderInteractionEffects {
            geometry_changed: awaiting_resize.is_some() && !preserve_awaiting,
            ..HeaderInteractionEffects::default()
        },
        TableInteraction::Resizing { session, .. } => {
            let mut effects = end_effects(&session.preview.key, session.preview.segment);
            effects.geometry_changed = true;
            effects
        }
        TableInteraction::Reordering {
            session,
            awaiting_resize,
            ..
        } => HeaderInteractionEffects {
            unpin: Some(HeaderPin {
                key: session.key,
                segment: session.segment,
            }),
            drop_indicator: Some(HeaderDropIndicator::Clear {
                segment: session.segment,
            }),
            release_capture: true,
            geometry_changed: awaiting_resize.is_some() && !preserve_awaiting,
            ..HeaderInteractionEffects::default()
        },
        TableInteraction::BodyPress { .. } | TableInteraction::SelectionDrag { .. } => {
            HeaderInteractionEffects {
                release_capture: true,
                ..HeaderInteractionEffects::default()
            }
        }
    }
}

fn end_effects<ColumnKey: TableKey>(
    key: &ColumnKey,
    segment: HeaderSegment,
) -> HeaderInteractionEffects<ColumnKey> {
    HeaderInteractionEffects {
        unpin: Some(HeaderPin {
            key: key.clone(),
            segment,
        }),
        release_capture: true,
        ..HeaderInteractionEffects::default()
    }
}

fn validate_layout_pair<CellInput, ColumnKey>(
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    layout: &ColumnLayoutSnapshot,
) -> Result<(), TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    if layout.revisions != snapshot.revisions()
        || layout.metrics.count() != snapshot.column_count()
        || !layout.constraint_width.is_finite()
        || layout.constraint_width < 0.0
    {
        return Err(TableDataError::invalid(
            "column layout does not belong to the exact captured snapshot",
        ));
    }
    Ok(())
}

fn validate_at<CellInput, ColumnKey>(
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    key: &ColumnKey,
    index: TableIndex,
    required: RequiredCapability,
) -> Result<(), TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    match snapshot.column_key(index) {
        TableLoadState::Ready(observed) if &observed == key => {}
        TableLoadState::Ready(_) => {
            return Err(TableDataError::invalid(
                "column inverse lookup did not resolve the pinned stable key",
            ));
        }
        TableLoadState::Error(error) => return Err(error),
        TableLoadState::Loading | TableLoadState::Stale(_) | TableLoadState::Empty => {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "pinned column key is not ready in the captured snapshot",
            ));
        }
    }
    let descriptor = match snapshot.descriptor(index) {
        TableLoadState::Ready(descriptor) if descriptor.key() == key => descriptor,
        TableLoadState::Ready(_) => {
            return Err(TableDataError::invalid(
                "column descriptor does not match the pinned stable key",
            ));
        }
        TableLoadState::Error(error) => return Err(error),
        TableLoadState::Loading | TableLoadState::Stale(_) | TableLoadState::Empty => {
            return Err(TableDataError::new(
                TableErrorKind::StaleIntent,
                "pinned column descriptor is not ready",
            ));
        }
    };
    let capabilities = descriptor.capabilities();
    let supported = match required {
        RequiredCapability::Sort => capabilities.sortable,
        RequiredCapability::Resize(expected) => capabilities.resize_bounds == Some(expected),
        RequiredCapability::Reorder => capabilities.reorderable,
        RequiredCapability::Ready => true,
    };
    if !supported {
        return Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "column capability changed during the operation",
        ));
    }
    Ok(())
}

fn resolve_session_index<CellInput, ColumnKey>(
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    key: &ColumnKey,
    observed_index: TableIndex,
    observed_order_revision: u64,
    segment: HeaderSegment,
    split: TableIndex,
    required: RequiredCapability,
) -> Result<TableIndex, TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    resolve_current_index(
        snapshot,
        key,
        observed_index,
        observed_order_revision,
        segment,
        split,
        required,
    )
}

fn resolve_current_index<CellInput, ColumnKey>(
    snapshot: &dyn TableColumnSnapshot<CellInput, ColumnKey>,
    key: &ColumnKey,
    observed_index: TableIndex,
    observed_order_revision: u64,
    segment: HeaderSegment,
    split: TableIndex,
    required: RequiredCapability,
) -> Result<TableIndex, TableDataError>
where
    CellInput: Send + Sync + 'static,
    ColumnKey: TableKey,
{
    let index = if snapshot.revisions().order == observed_order_revision {
        observed_index
    } else {
        snapshot.display_index_of(key).ok_or_else(|| {
            TableDataError::new(
                TableErrorKind::StaleIntent,
                "pinned stable key disappeared after column order changed",
            )
        })?
    };
    validate_at(snapshot, key, index, required)?;
    if segment_for(index, split.min(snapshot.column_count())) != segment {
        return Err(TableDataError::new(
            TableErrorKind::StaleIntent,
            "pinned stable key crossed the frozen segment boundary",
        ));
    }
    Ok(index)
}

fn segment_for(index: TableIndex, split: TableIndex) -> HeaderSegment {
    if index < split {
        HeaderSegment::Frozen
    } else {
        HeaderSegment::Scrolling
    }
}

fn boundary_is_legal(
    segment: HeaderSegment,
    boundary: TableIndex,
    split: TableIndex,
    count: TableIndex,
) -> bool {
    match segment {
        HeaderSegment::Frozen => boundary <= split,
        HeaderSegment::Scrolling => boundary >= split && boundary <= count,
    }
}

fn geometry_error(error: impl std::fmt::Display) -> TableDataError {
    TableDataError::invalid(format!("invalid header operation geometry: {error}"))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kui::composites::{AxisExtents, AxisMeasurement, AxisPosition, TableIndex};
    use kui::layout::Rect;

    use super::*;
    use crate::source::{
        ColumnCapabilities, ColumnLayoutSnapshot, ColumnLayoutSummary, ColumnResizeBounds,
        ColumnRevisions, ColumnWidth, IntentReceipt, IntentToken, SortDescriptor, SortDirection,
        TableColumnDescriptor, TableColumnSnapshot, TableDataError, TableLoadState,
    };

    #[derive(Clone)]
    struct Snapshot {
        order: Arc<[u64]>,
        widths: Arc<[f64]>,
        capabilities: ColumnCapabilities,
        revisions: ColumnRevisions,
        inverse_override: Option<(u64, TableIndex)>,
        unavailable_key: Option<TableIndex>,
        key_error: Option<(TableIndex, TableDataError)>,
        descriptor_error: Option<(TableIndex, TableDataError)>,
    }

    impl Snapshot {
        fn new(order: impl Into<Arc<[u64]>>) -> Self {
            let order = order.into();
            let widths = vec![80.0; order.len()].into();
            Self {
                order,
                widths,
                capabilities: ColumnCapabilities {
                    sortable: true,
                    resize_bounds: Some(resize_bounds()),
                    reorderable: true,
                    row_header: false,
                },
                revisions: ColumnRevisions::default(),
                inverse_override: None,
                unavailable_key: None,
                key_error: None,
                descriptor_error: None,
            }
        }

        fn with_widths(mut self, widths: impl Into<Arc<[f64]>>) -> Self {
            self.widths = widths.into();
            self
        }

        fn with_revisions(mut self, revisions: ColumnRevisions) -> Self {
            self.revisions = revisions;
            self
        }

        fn with_capabilities(mut self, capabilities: ColumnCapabilities) -> Self {
            self.capabilities = capabilities;
            self
        }

        fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
            let count = TableIndex::new(self.order.len() as u64);
            let base = AxisExtents::uniform(count, 80.0)
                .expect("test metrics are valid")
                .snapshot();
            let measurements = self
                .widths
                .iter()
                .enumerate()
                .filter_map(|(index, width)| {
                    (*width != 80.0).then_some(AxisMeasurement {
                        index: TableIndex::new(index as u64),
                        extent: *width,
                    })
                })
                .collect::<Vec<_>>();
            if measurements.is_empty() {
                base
            } else {
                base.applying_measurements(AxisPosition::START, &measurements)
                    .expect("test measurements are valid")
                    .extents
            }
        }
    }

    impl TableColumnSnapshot<String, u64> for Snapshot {
        fn revisions(&self) -> ColumnRevisions {
            self.revisions
        }

        fn column_count(&self) -> TableIndex {
            TableIndex::new(self.order.len() as u64)
        }

        fn column_key(&self, column: TableIndex) -> TableLoadState<u64> {
            if let Some((error_column, error)) = &self.key_error
                && *error_column == column
            {
                return TableLoadState::Error(error.clone());
            }
            if self.unavailable_key == Some(column) {
                return TableLoadState::Loading;
            }
            self.order
                .get(column.get() as usize)
                .copied()
                .map_or(TableLoadState::Empty, TableLoadState::Ready)
        }

        fn descriptor(
            &self,
            column: TableIndex,
        ) -> TableLoadState<Arc<TableColumnDescriptor<String, u64>>> {
            if let Some((error_column, error)) = &self.descriptor_error
                && *error_column == column
            {
                return TableLoadState::Error(error.clone());
            }
            let TableLoadState::Ready(key) = self.column_key(column) else {
                return TableLoadState::Empty;
            };
            TableLoadState::Ready(Arc::new(TableColumnDescriptor::text(
                key,
                format!("Column {key}"),
                ColumnWidth::fixed(self.widths[column.get() as usize])
                    .expect("test width is valid"),
                self.capabilities,
            )))
        }

        fn metrics(&self) -> kui::composites::AxisExtentSnapshot {
            Snapshot::metrics(self)
        }

        fn layout_summary(&self) -> ColumnLayoutSummary {
            ColumnLayoutSummary::default()
        }

        fn layout_for(
            &self,
            constraint_width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            let metrics = self.metrics();
            Ok(ColumnLayoutSnapshot {
                revisions: self.revisions,
                constraint_width,
                total_estimate: metrics
                    .estimated_total()
                    .map_err(|error| TableDataError::invalid(error.to_string()))?,
                metrics,
            })
        }

        fn layout_for_resize_preview(
            &self,
            constraint_width: f64,
            column: &u64,
            observed_index: TableIndex,
            width: f64,
        ) -> Result<ColumnLayoutSnapshot, TableDataError> {
            match self.column_key(observed_index) {
                TableLoadState::Ready(observed) if observed == *column => {}
                _ => {
                    return Err(TableDataError::new(
                        TableErrorKind::StaleIntent,
                        "test resize key moved",
                    ));
                }
            }
            let bounds = self.capabilities.resize_bounds.ok_or_else(|| {
                TableDataError::new(TableErrorKind::StaleIntent, "test column is not resizable")
            })?;
            let committed = self.layout_for(constraint_width)?;
            committed.sparse_resize_preview(observed_index, bounds.clamp(width)?)
        }

        fn display_index_of(&self, key: &u64) -> Option<TableIndex> {
            if let Some((override_key, index)) = self.inverse_override
                && override_key == *key
            {
                return Some(index);
            }
            self.order
                .iter()
                .position(|candidate| candidate == key)
                .map(|index| TableIndex::new(index as u64))
        }
    }

    fn target(key: u64, index: u64, segment: HeaderSegment) -> HeaderOperationTarget<u64> {
        HeaderOperationTarget {
            key,
            global_column: TableIndex::new(index),
            segment,
            capabilities: ColumnCapabilities {
                sortable: true,
                resize_bounds: Some(resize_bounds()),
                reorderable: true,
                row_header: false,
            },
            bounds: Rect::from_xywh(index as f32 * 80.0, 0.0, 80.0, 24.0),
        }
    }

    fn resize_bounds() -> ColumnResizeBounds {
        ColumnResizeBounds::new(24.0, None).expect("test resize bounds are valid")
    }

    fn tokens(start: u64) -> impl Fn() -> Result<IntentToken, TableDataError> {
        let next = AtomicU64::new(start);
        move || {
            let value = next.fetch_add(1, Ordering::Relaxed);
            IntentToken::new(value)
        }
    }

    fn committed_sort(descriptors: impl Into<Arc<[SortDescriptor<u64>]>>) -> CommittedSort<u64> {
        CommittedSort::new(descriptors.into()).expect("test sort keys are unique")
    }

    #[test]
    fn sort_cycle_uses_the_stable_key_from_the_exact_reordered_snapshot() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([3, 1, 2]));
        let fresh = tokens(7);
        let candidate = target(3, 0, HeaderSegment::Frozen);

        let ascending = sort_request(&candidate, &snapshot, &CommittedSort::default(), &fresh)
            .unwrap()
            .unwrap();
        assert_eq!(ascending.token, IntentToken::new(7).unwrap());
        assert_eq!(
            ascending.descriptors.as_ref(),
            &[SortDescriptor {
                column: 3,
                direction: SortDirection::Ascending,
            }]
        );

        let descending = sort_request(
            &candidate,
            &snapshot,
            &committed_sort(Arc::clone(&ascending.descriptors)),
            &fresh,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            descending.descriptors.as_ref(),
            &[SortDescriptor {
                column: 3,
                direction: SortDirection::Descending,
            }]
        );

        let cleared = sort_request(
            &candidate,
            &snapshot,
            &committed_sort(Arc::clone(&descending.descriptors)),
            &fresh,
        )
        .unwrap()
        .unwrap();
        assert!(cleared.descriptors.is_empty());
    }

    #[test]
    fn operation_validation_preserves_exact_source_error_classification() {
        let cases = [
            TableDataError::new(TableErrorKind::InvalidSource, "invalid key projection"),
            TableDataError::new(
                TableErrorKind::Permanent,
                "descriptor permanently unavailable",
            ),
            TableDataError::new(
                TableErrorKind::BudgetExceeded,
                "descriptor budget exhausted",
            ),
        ];
        for (index, expected) in cases.into_iter().enumerate() {
            let mut snapshot = Snapshot::new(Arc::<[u64]>::from([1]));
            if index == 0 {
                snapshot.key_error = Some((TableIndex::ZERO, expected.clone()));
            } else {
                snapshot.descriptor_error = Some((TableIndex::ZERO, expected.clone()));
            }
            assert_eq!(
                validate_at(
                    &snapshot,
                    &1,
                    TableIndex::ZERO,
                    RequiredCapability::Resize(resize_bounds()),
                )
                .unwrap_err(),
                expected,
            );
        }
    }

    #[test]
    fn resize_noop_dispatches_nothing_and_releases_the_pin_once() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let layout = snapshot.layout_for(240.0).unwrap();
        let mut state = TableInteraction::<(), u64>::idle();
        let begin = state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &snapshot,
                layout,
            )
            .unwrap();
        assert_eq!(begin.pin.as_ref().map(|pin| pin.key), Some(2));

        let token_calls = AtomicU64::new(0);
        let dispatch_calls = AtomicU64::new(0);
        let end = state
            .finish_resize(
                &snapshot,
                TableIndex::new(1),
                &|| {
                    token_calls.fetch_add(1, Ordering::Relaxed);
                    IntentToken::new(1)
                },
                |_| {
                    dispatch_calls.fetch_add(1, Ordering::Relaxed);
                    unreachable!("a no-op resize must not dispatch")
                },
            )
            .unwrap();
        assert_eq!(token_calls.load(Ordering::Relaxed), 0);
        assert_eq!(dispatch_calls.load(Ordering::Relaxed), 0);
        assert_eq!(end.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert!(end.release_capture);
        assert!(state.resize_preview().is_none());
    }

    #[test]
    fn resize_preview_and_request_clamp_to_the_descriptor_owned_minimum() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_resize(
                target(1, 0, HeaderSegment::Scrolling),
                100.0,
                &snapshot,
                snapshot.layout_for(240.0).unwrap(),
            )
            .unwrap();
        state
            .update_resize(
                -1_000.0,
                &snapshot.layout_for(240.0).unwrap(),
                &snapshot,
                TableIndex::ZERO,
            )
            .unwrap();
        assert_eq!(state.resize_preview().unwrap().width, 24.0);

        state
            .finish_resize(&snapshot, TableIndex::ZERO, &tokens(8), |request| {
                assert_eq!(request.width, 24.0);
                IntentReceipt::Accepted {
                    token: request.token,
                }
            })
            .unwrap();
    }

    #[test]
    fn accepted_resize_waits_for_a_relevant_metrics_publication() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &base,
                base.layout_for(240.0).unwrap(),
            )
            .unwrap();
        state
            .update_resize(
                160.0,
                &base.layout_for(240.0).unwrap(),
                &base,
                TableIndex::new(1),
            )
            .unwrap();
        let end = state
            .finish_resize(&base, TableIndex::new(1), &tokens(9), |request| {
                assert_eq!(request.column, 2);
                assert_eq!(request.width, 140.0);
                IntentReceipt::Accepted {
                    token: request.token,
                }
            })
            .unwrap();
        assert_eq!(end.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert_eq!(
            state.resize_preview().unwrap().token,
            Some(IntentToken::new(9).unwrap())
        );

        let unrelated = base.clone().with_revisions(ColumnRevisions {
            content: 1,
            metrics: 1,
            ..base.revisions
        });
        let effects = state
            .observe_columns(
                &unrelated,
                TableIndex::new(1),
                &unrelated.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert!(
            effects.geometry_changed,
            "preview rebases on current metrics"
        );
        assert!(state.resize_preview().is_some());

        let committed = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]))
            .with_widths(Arc::<[f64]>::from([80.0, 140.0, 80.0]))
            .with_revisions(ColumnRevisions {
                metrics: 2,
                ..base.revisions
            });
        let effects = state
            .observe_columns(
                &committed,
                TableIndex::new(1),
                &committed.layout_for(240.0).unwrap(),
                true,
            )
            .unwrap();
        assert!(effects.geometry_changed);
        assert!(state.resize_preview().is_none());
    }

    #[test]
    fn active_resize_follows_key_across_an_unrelated_reorder() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &base,
                base.layout_for(240.0).unwrap(),
            )
            .unwrap();
        state
            .update_resize(
                120.0,
                &base.layout_for(240.0).unwrap(),
                &base,
                TableIndex::new(1),
            )
            .unwrap();

        let reordered =
            Snapshot::new(Arc::<[u64]>::from([3, 1, 2])).with_revisions(ColumnRevisions {
                order: 1,
                ..base.revisions
            });
        let effects = state
            .observe_columns(
                &reordered,
                TableIndex::new(1),
                &reordered.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert!(effects.unpin.is_none());
        assert_eq!(
            state.resize_preview().unwrap().observed_index,
            TableIndex::new(2)
        );
        assert_eq!(state.resize_preview().unwrap().width, 100.0);
    }

    #[test]
    fn schema_or_capability_loss_cancels_and_unpins() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_reorder(target(2, 1, HeaderSegment::Scrolling), 100.0, &base)
            .unwrap();
        let reset = base.clone().with_revisions(ColumnRevisions {
            schema: 1,
            ..base.revisions
        });
        let effects = state
            .observe_columns(
                &reset,
                TableIndex::new(1),
                &reset.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert_eq!(effects.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert!(effects.release_capture);
        assert!(state.is_idle());

        state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &base,
                base.layout_for(240.0).unwrap(),
            )
            .unwrap();
        let capability_loss = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]))
            .with_capabilities(ColumnCapabilities {
                resize_bounds: None,
                ..base.capabilities
            })
            .with_revisions(ColumnRevisions {
                order: 1,
                ..base.revisions
            });
        let effects = state
            .observe_columns(
                &capability_loss,
                TableIndex::new(1),
                &capability_loss.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert_eq!(effects.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert!(state.is_idle());
    }

    #[test]
    fn reorder_dispatches_only_a_same_segment_non_noop_stable_boundary() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3, 4]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_reorder(target(3, 2, HeaderSegment::Scrolling), 180.0, &snapshot)
            .unwrap();
        let drop_target = target(2, 1, HeaderSegment::Scrolling);
        let effects = state
            .update_reorder(90.0, &drop_target, &snapshot, TableIndex::new(1))
            .unwrap();
        assert!(matches!(
            effects.drop_indicator,
            Some(HeaderDropIndicator::Set {
                segment: HeaderSegment::Scrolling,
                ..
            })
        ));
        let mut request = None;
        state.finish_reorder(&snapshot, TableIndex::new(1), &tokens(17), |value| {
            request = Some(value.clone());
            IntentReceipt::Accepted { token: value.token }
        });
        let request = request.expect("non-noop reorder dispatches");
        assert_eq!(request.column, 3);
        assert_eq!(request.before, Some(2));
        assert_eq!(request.token, IntentToken::new(17).unwrap());

        state
            .begin_reorder(target(2, 1, HeaderSegment::Scrolling), 100.0, &snapshot)
            .unwrap();
        let frozen_target = target(1, 0, HeaderSegment::Frozen);
        state
            .update_reorder(10.0, &frozen_target, &snapshot, TableIndex::new(1))
            .unwrap();
        let calls = AtomicU64::new(0);
        state.finish_reorder(&snapshot, TableIndex::new(1), &tokens(18), |_| {
            calls.fetch_add(1, Ordering::Relaxed);
            unreachable!("cross-segment reorder must not dispatch")
        });
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn segment_end_boundaries_use_only_ready_stable_keys() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3, 4]));
        let fresh = tokens(30);

        let mut frozen = TableInteraction::<(), u64>::idle();
        frozen
            .begin_reorder(target(1, 0, HeaderSegment::Frozen), 20.0, &snapshot)
            .unwrap();
        let last_frozen = target(2, 1, HeaderSegment::Frozen);
        frozen
            .update_reorder(159.0, &last_frozen, &snapshot, TableIndex::new(2))
            .unwrap();
        let mut frozen_request = None;
        frozen.finish_reorder(&snapshot, TableIndex::new(2), &fresh, |request| {
            frozen_request = Some(request.clone());
            IntentReceipt::Accepted {
                token: request.token,
            }
        });
        assert_eq!(frozen_request.unwrap().before, Some(3));

        let mut unavailable = snapshot.clone();
        unavailable.unavailable_key = Some(TableIndex::new(2));
        let mut frozen = TableInteraction::<(), u64>::idle();
        frozen
            .begin_reorder(target(1, 0, HeaderSegment::Frozen), 20.0, &unavailable)
            .unwrap();
        frozen
            .update_reorder(159.0, &last_frozen, &unavailable, TableIndex::new(2))
            .unwrap();
        let token_calls = AtomicU64::new(0);
        frozen.finish_reorder(
            &unavailable,
            TableIndex::new(2),
            &|| {
                token_calls.fetch_add(1, Ordering::Relaxed);
                IntentToken::new(31)
            },
            |_| unreachable!("an unavailable boundary cannot dispatch"),
        );
        assert_eq!(token_calls.load(Ordering::Relaxed), 0);

        let mut scrolling = TableInteraction::<(), u64>::idle();
        scrolling
            .begin_reorder(target(3, 2, HeaderSegment::Scrolling), 180.0, &snapshot)
            .unwrap();
        let last = target(4, 3, HeaderSegment::Scrolling);
        scrolling
            .update_reorder(319.0, &last, &snapshot, TableIndex::new(2))
            .unwrap();
        let mut scrolling_request = None;
        scrolling.finish_reorder(&snapshot, TableIndex::new(2), &tokens(32), |request| {
            scrolling_request = Some(request.clone());
            IntentReceipt::Accepted {
                token: request.token,
            }
        });
        assert_eq!(scrolling_request.unwrap().before, None);
    }

    #[test]
    fn reorder_immediately_before_or_after_self_is_a_zero_token_noop() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        for pointer_x in [81.0, 159.0] {
            let mut state = TableInteraction::<(), u64>::idle();
            let own = target(2, 1, HeaderSegment::Scrolling);
            state.begin_reorder(own.clone(), 120.0, &snapshot).unwrap();
            state
                .update_reorder(pointer_x, &own, &snapshot, TableIndex::new(1))
                .unwrap();
            let token_calls = AtomicU64::new(0);
            state.finish_reorder(
                &snapshot,
                TableIndex::new(1),
                &|| {
                    token_calls.fetch_add(1, Ordering::Relaxed);
                    IntentToken::new(40)
                },
                |_| unreachable!("an unchanged insertion boundary cannot dispatch"),
            );
            assert_eq!(token_calls.load(Ordering::Relaxed), 0);
        }
    }

    #[test]
    fn immediate_resize_rejection_or_supersession_clears_the_preview() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        for superseded in [false, true] {
            let mut state = TableInteraction::<(), u64>::idle();
            state
                .begin_resize(
                    target(2, 1, HeaderSegment::Scrolling),
                    100.0,
                    &snapshot,
                    snapshot.layout_for(240.0).unwrap(),
                )
                .unwrap();
            state
                .update_resize(
                    130.0,
                    &snapshot.layout_for(240.0).unwrap(),
                    &snapshot,
                    TableIndex::new(1),
                )
                .unwrap();
            let effects = state
                .finish_resize(&snapshot, TableIndex::new(1), &tokens(50), |request| {
                    if superseded {
                        IntentReceipt::Superseded {
                            token: request.token,
                            by: IntentToken::new(99).unwrap(),
                        }
                    } else {
                        IntentReceipt::Rejected {
                            token: request.token,
                            error: TableDataError::invalid("read only"),
                        }
                    }
                })
                .unwrap();
            assert!(effects.geometry_changed);
            assert!(state.resize_preview().is_none());
        }
    }

    #[test]
    fn accepted_preview_ignores_content_and_order_but_resolves_on_relevant_metrics_or_key_loss() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let accepted = |state: &mut TableInteraction<(), u64>| {
            state
                .begin_resize(
                    target(2, 1, HeaderSegment::Scrolling),
                    100.0,
                    &base,
                    base.layout_for(240.0).unwrap(),
                )
                .unwrap();
            state
                .update_resize(
                    140.0,
                    &base.layout_for(240.0).unwrap(),
                    &base,
                    TableIndex::new(1),
                )
                .unwrap();
            state
                .finish_resize(&base, TableIndex::new(1), &tokens(60), |request| {
                    IntentReceipt::Accepted {
                        token: request.token,
                    }
                })
                .unwrap();
        };

        let mut state = TableInteraction::<(), u64>::idle();
        accepted(&mut state);
        let reordered =
            Snapshot::new(Arc::<[u64]>::from([3, 1, 2])).with_revisions(ColumnRevisions {
                content: 1,
                order: 1,
                ..base.revisions
            });
        state
            .observe_columns(
                &reordered,
                TableIndex::new(1),
                &reordered.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert_eq!(
            state.resize_preview().map(|preview| preview.observed_index),
            Some(TableIndex::new(2))
        );

        let different_width = reordered
            .clone()
            .with_widths(Arc::<[f64]>::from([80.0, 80.0, 95.0]))
            .with_revisions(ColumnRevisions {
                metrics: 1,
                ..reordered.revisions
            });
        state
            .observe_columns(
                &different_width,
                TableIndex::new(1),
                &different_width.layout_for(240.0).unwrap(),
                true,
            )
            .unwrap();
        assert!(state.resize_preview().is_none());

        let mut state = TableInteraction::<(), u64>::idle();
        accepted(&mut state);
        let missing = Snapshot::new(Arc::<[u64]>::from([1, 3])).with_revisions(ColumnRevisions {
            order: 1,
            ..base.revisions
        });
        let effects = state
            .observe_columns(
                &missing,
                TableIndex::new(1),
                &missing.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert!(effects.error.is_some());
        assert!(state.resize_preview().is_none());
    }

    #[test]
    fn replacing_an_active_session_releases_old_capture_and_requests_new_ownership() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        let first = state
            .begin_reorder(target(2, 1, HeaderSegment::Scrolling), 100.0, &snapshot)
            .unwrap();
        assert!(first.acquire_capture);
        assert!(!first.release_capture);

        let replacement = state
            .begin_resize(
                target(3, 2, HeaderSegment::Scrolling),
                180.0,
                &snapshot,
                snapshot.layout_for(240.0).unwrap(),
            )
            .unwrap();
        assert!(replacement.release_capture);
        assert!(replacement.acquire_capture);
        assert_eq!(replacement.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert_eq!(replacement.pin.as_ref().map(|pin| pin.key), Some(3));
    }

    #[test]
    fn selection_source_change_does_not_cancel_a_header_session() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_reorder(target(2, 1, HeaderSegment::Scrolling), 100.0, &snapshot)
            .unwrap();
        let effects = state.cancel_selection();
        assert!(effects.unpin.is_none());
        assert!(!effects.release_capture);
        assert!(!state.is_idle());
    }

    #[test]
    fn structural_column_mismatch_atomically_idles_pending_selection_state() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let revisions = SelectionRevisions {
            column_order: base.revisions.order,
            column_schema: base.revisions.schema,
            ..SelectionRevisions::default()
        };
        for dragging in [false, true] {
            let cell = CellVicinity::new(TableIndex::ZERO, TableIndex::ZERO);
            let mut state = TableInteraction::<(), u64>::idle();
            state
                .begin_body_press(SelectionPointerState {
                    revisions,
                    pressed: cell,
                    anchor: cell,
                    latest: cell,
                    modifiers: Modifiers::default(),
                    row_header: false,
                    baseline: CellSelection::default(),
                })
                .expect("idle coordinator accepts a body press");
            if dragging {
                state
                    .begin_selection_drag(revisions)
                    .expect("pending press becomes a selection drag");
            }

            let changed = base.clone().with_revisions(ColumnRevisions {
                order: 1,
                ..base.revisions
            });
            let effects = state
                .observe_columns(
                    &changed,
                    TableIndex::ZERO,
                    &changed.layout_for(240.0).unwrap(),
                    false,
                )
                .unwrap();

            assert!(effects.release_capture);
            assert!(state.is_idle());
            assert!(!state.has_selection_interaction());
        }
    }

    #[test]
    fn beginning_reorder_supersedes_an_awaiting_resize_preview() {
        let snapshot = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &snapshot,
                snapshot.layout_for(240.0).unwrap(),
            )
            .unwrap();
        state
            .update_resize(
                130.0,
                &snapshot.layout_for(240.0).unwrap(),
                &snapshot,
                TableIndex::new(1),
            )
            .unwrap();
        state
            .finish_resize(&snapshot, TableIndex::new(1), &tokens(70), |request| {
                IntentReceipt::Accepted {
                    token: request.token,
                }
            })
            .unwrap();
        assert!(state.resize_preview().is_some());

        let effects = state
            .begin_reorder(target(3, 2, HeaderSegment::Scrolling), 180.0, &snapshot)
            .unwrap();
        assert!(effects.geometry_changed);
        assert!(state.resize_preview().is_none());
    }

    #[test]
    fn invalid_inverse_lookup_never_retargets_a_pinned_key() {
        let base = Snapshot::new(Arc::<[u64]>::from([1, 2, 3]));
        let mut state = TableInteraction::<(), u64>::idle();
        state
            .begin_resize(
                target(2, 1, HeaderSegment::Scrolling),
                100.0,
                &base,
                base.layout_for(240.0).unwrap(),
            )
            .unwrap();
        let mut invalid =
            Snapshot::new(Arc::<[u64]>::from([1, 3, 2])).with_revisions(ColumnRevisions {
                order: 1,
                ..base.revisions
            });
        invalid.inverse_override = Some((2, TableIndex::new(1)));
        let effects = state
            .observe_columns(
                &invalid,
                TableIndex::new(1),
                &invalid.layout_for(240.0).unwrap(),
                false,
            )
            .unwrap();
        assert_eq!(effects.unpin.as_ref().map(|pin| pin.key), Some(2));
        assert!(state.is_idle());
    }
}
