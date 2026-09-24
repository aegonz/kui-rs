use std::sync::Arc;

/// Broad recovery policy attached to a table source failure.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TableErrorKind {
    Retryable,
    Permanent,
    InvalidSource,
    StaleIntent,
    BudgetExceeded,
    WouldBlock,
}

/// An owned, thread-safe source error suitable for immutable snapshots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TableDataError {
    pub kind: TableErrorKind,
    pub message: Arc<str>,
}

impl TableDataError {
    pub fn new(kind: TableErrorKind, message: impl Into<Arc<str>>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    pub fn invalid(message: impl Into<Arc<str>>) -> Self {
        Self::new(TableErrorKind::InvalidSource, message)
    }

    pub fn retryable(message: impl Into<Arc<str>>) -> Self {
        Self::new(TableErrorKind::Retryable, message)
    }

    pub fn would_block(message: impl Into<Arc<str>>) -> Self {
        Self::new(TableErrorKind::WouldBlock, message)
    }
}

impl std::fmt::Display for TableDataError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for TableDataError {}

/// Load state for an individual logical source value.
#[derive(Clone, Debug, PartialEq)]
pub enum TableLoadState<T> {
    Loading,
    Ready(T),
    Stale(T),
    Empty,
    Error(TableDataError),
}
