use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;

use crate::{IntentToken, TableDataError, TableDiagnosticsSnapshot};

#[derive(Clone)]
pub struct DeterministicIntentTokens {
    next: Arc<AtomicU64>,
}

impl DeterministicIntentTokens {
    #[must_use]
    pub fn starting_at(next: NonZeroU64) -> Self {
        Self {
            next: Arc::new(AtomicU64::new(next.get())),
        }
    }

    pub fn fresh(&self) -> Result<IntentToken, TableDataError> {
        let value = self
            .next
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1).filter(|next| *next != 0)
            })
            .map_err(|_| TableDataError::invalid("deterministic intent tokens exhausted"))?;
        IntentToken::new(value)
    }
}

#[derive(Clone)]
pub struct TableDiagnosticsProbe {
    latest: Arc<ArcSwap<TableDiagnosticsSnapshot>>,
}

impl TableDiagnosticsProbe {
    #[must_use]
    pub fn new() -> Self {
        Self {
            latest: Arc::new(ArcSwap::from_pointee(TableDiagnosticsSnapshot::default())),
        }
    }

    #[must_use]
    pub fn snapshot(&self) -> TableDiagnosticsSnapshot {
        *self.latest.load_full()
    }

    pub(crate) fn publish(&self, snapshot: TableDiagnosticsSnapshot) {
        self.latest.store(Arc::new(snapshot));
    }

    pub(crate) fn same_state(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.latest, &other.latest)
    }
}

impl Default for TableDiagnosticsProbe {
    fn default() -> Self {
        Self::new()
    }
}
