use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{TableDataError, TableErrorKind};

static NEXT_INTENT_TOKEN: AtomicU64 = AtomicU64::new(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct IntentToken(NonZeroU64);

impl IntentToken {
    pub fn new(value: u64) -> Result<Self, TableDataError> {
        NonZeroU64::new(value).map(Self).ok_or_else(|| {
            TableDataError::new(
                TableErrorKind::InvalidSource,
                "intent token must be nonzero",
            )
        })
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }

    pub fn fresh() -> Result<Self, TableDataError> {
        let value = NEXT_INTENT_TOKEN
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                current.checked_add(1).filter(|next| *next != 0)
            })
            .map_err(|_| {
                TableDataError::new(
                    TableErrorKind::InvalidSource,
                    "intent token sequence exhausted",
                )
            })?;
        // The sequence starts at one and the update rejects zero/wrap.
        Ok(Self(NonZeroU64::new(value).expect("checked nonzero token")))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SortDirection {
    Ascending,
    Descending,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SortDescriptor<ColumnKey> {
    pub column: ColumnKey,
    pub direction: SortDirection,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SortRequest<ColumnKey> {
    pub token: IntentToken,
    pub descriptors: Arc<[SortDescriptor<ColumnKey>]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ResizeRequest<ColumnKey> {
    pub token: IntentToken,
    pub column: ColumnKey,
    pub width: f64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReorderRequest<ColumnKey> {
    pub token: IntentToken,
    pub column: ColumnKey,
    pub before: Option<ColumnKey>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntentReceipt {
    Accepted {
        token: IntentToken,
    },
    Rejected {
        token: IntentToken,
        error: TableDataError,
    },
    Superseded {
        token: IntentToken,
        by: IntentToken,
    },
}

impl IntentReceipt {
    pub const fn token(&self) -> IntentToken {
        match self {
            Self::Accepted { token }
            | Self::Rejected { token, .. }
            | Self::Superseded { token, .. } => *token,
        }
    }
}

impl<ColumnKey> SortRequest<ColumnKey> {
    pub fn single(column: ColumnKey, direction: SortDirection, token: IntentToken) -> Self {
        Self {
            token,
            descriptors: Arc::from([SortDescriptor { column, direction }]),
        }
    }
}

impl<ColumnKey> ReorderRequest<ColumnKey> {
    pub fn move_before(column: ColumnKey, before: ColumnKey, token: IntentToken) -> Self {
        Self {
            token,
            column,
            before: Some(before),
        }
    }
}
