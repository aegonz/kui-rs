use std::num::NonZeroU64;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tokio::sync::watch;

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

/// Where an admitted intent ended. `Pending` until the source settles it to
/// exactly one terminal state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntentState {
    Pending,
    /// The source published a snapshot that carries the intent.
    Committed,
    /// A newer intent of the same source replaced it before it committed.
    Superseded {
        by: IntentToken,
    },
    /// The source gave up on it; the committed state is unchanged.
    Rejected {
        error: TableDataError,
    },
}

impl IntentState {
    pub const fn is_settled(&self) -> bool {
        !matches!(self, Self::Pending)
    }
}

/// How an accepted intent ends. Readable without waiting (`state`) and
/// awaitable (`settled`); every clone observes the same settlement.
#[derive(Clone, Debug)]
pub struct IntentCompletion {
    inner: CompletionInner,
}

#[derive(Clone, Debug)]
enum CompletionInner {
    /// Settled when it was created. Allocates nothing.
    Resolved(IntentState),
    /// Settled later through the paired [`IntentSettler`].
    Channel(watch::Receiver<IntentState>),
}

impl IntentCompletion {
    /// A pending completion and the settler that ends it.
    pub fn channel() -> (IntentSettler, Self) {
        let (sender, receiver) = watch::channel(IntentState::Pending);
        (
            IntentSettler {
                sender: Some(sender),
            },
            Self {
                inner: CompletionInner::Channel(receiver),
            },
        )
    }

    /// A completion that is already settled, for an intent a source commits
    /// or rejects at admission. `Pending` can never settle here, so it reads
    /// `Rejected`, like a channel whose settler dropped unsettled.
    pub fn resolved(state: IntentState) -> Self {
        Self {
            inner: CompletionInner::Resolved(terminal(
                state,
                "the source resolved this intent to Pending, which is not a terminal state",
            )),
        }
    }

    pub fn state(&self) -> IntentState {
        match &self.inner {
            CompletionInner::Resolved(state) => state.clone(),
            CompletionInner::Channel(receiver) => receiver.borrow().clone(),
        }
    }

    pub fn is_settled(&self) -> bool {
        match &self.inner {
            CompletionInner::Resolved(state) => state.is_settled(),
            CompletionInner::Channel(receiver) => receiver.borrow().is_settled(),
        }
    }

    /// Wait for the terminal state. Returns at once when it is already
    /// settled, including before this call started.
    pub async fn settled(&self) -> IntentState {
        let mut receiver = match &self.inner {
            CompletionInner::Resolved(state) => return state.clone(),
            CompletionInner::Channel(receiver) => receiver.clone(),
        };
        match receiver.wait_for(IntentState::is_settled).await {
            Ok(state) => state.clone(),
            Err(_) => IntentState::Rejected {
                error: TableDataError::invalid("intent completion closed before it settled"),
            },
        }
    }
}

impl PartialEq for IntentCompletion {
    /// Two completions are equal when they observe the same channel, or when
    /// both are settled to the same state.
    fn eq(&self, other: &Self) -> bool {
        if let (CompletionInner::Channel(left), CompletionInner::Channel(right)) =
            (&self.inner, &other.inner)
            && left.same_channel(right)
        {
            return true;
        }
        let state = self.state();
        state.is_settled() && state == other.state()
    }
}

impl Eq for IntentCompletion {}

/// The source's half of a pending [`IntentCompletion`]. Settling consumes
/// it; dropping it unsettled, or settling it to `Pending`, settles the
/// completion `Rejected`, so no completion waits for ever.
#[derive(Debug)]
pub struct IntentSettler {
    sender: Option<watch::Sender<IntentState>>,
}

impl IntentSettler {
    pub fn settle(mut self, state: IntentState) {
        if let Some(sender) = self.sender.take() {
            sender.send_replace(terminal(
                state,
                "the source settled this intent to Pending, which is not a terminal state",
            ));
        }
    }
}

/// `state` when it is terminal. A completion handed `Pending` as its final
/// state would never settle, so it reads `Rejected` instead.
fn terminal(state: IntentState, misuse: &'static str) -> IntentState {
    if state.is_settled() {
        state
    } else {
        IntentState::Rejected {
            error: TableDataError::invalid(misuse),
        }
    }
}

impl Drop for IntentSettler {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            sender.send_replace(IntentState::Rejected {
                error: TableDataError::invalid("the source dropped this intent before it settled"),
            });
        }
    }
}

/// A source's answer at admission. `Accepted` carries the completion that
/// settles when the intent commits, is superseded or is rejected later.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum IntentReceipt {
    Accepted {
        token: IntentToken,
        completion: IntentCompletion,
    },
    Rejected {
        token: IntentToken,
        error: TableDataError,
    },
}

impl IntentReceipt {
    /// Accepted and already committed: the source applied the intent at
    /// admission. Allocates nothing.
    pub fn committed(token: IntentToken) -> Self {
        Self::Accepted {
            token,
            completion: IntentCompletion::resolved(IntentState::Committed),
        }
    }

    pub const fn rejected(token: IntentToken, error: TableDataError) -> Self {
        Self::Rejected { token, error }
    }

    pub const fn token(&self) -> IntentToken {
        match self {
            Self::Accepted { token, .. } | Self::Rejected { token, .. } => *token,
        }
    }

    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }

    pub const fn completion(&self) -> Option<&IntentCompletion> {
        match self {
            Self::Accepted { completion, .. } => Some(completion),
            Self::Rejected { .. } => None,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn token(value: u64) -> IntentToken {
        IntentToken::new(value).expect("test tokens are nonzero")
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("test runtime builds")
    }

    #[test]
    fn a_resolved_completion_reports_its_state_without_waiting() {
        let completion = IntentCompletion::resolved(IntentState::Committed);
        assert!(completion.is_settled());
        assert_eq!(completion.state(), IntentState::Committed);
        assert_eq!(
            runtime().block_on(completion.settled()),
            IntentState::Committed
        );
    }

    #[test]
    fn settling_wakes_a_waiting_clone() {
        let (settler, completion) = IntentCompletion::channel();
        assert_eq!(completion.state(), IntentState::Pending);
        assert!(!completion.is_settled());
        let waiter = completion.clone();
        let state = runtime().block_on(async move {
            let waiting = tokio::spawn(async move { waiter.settled().await });
            tokio::task::yield_now().await;
            settler.settle(IntentState::Superseded { by: token(2) });
            waiting.await.expect("waiter task completes")
        });
        assert_eq!(state, IntentState::Superseded { by: token(2) });
        assert_eq!(completion.state(), IntentState::Superseded { by: token(2) });
    }

    #[test]
    fn dropping_an_unsettled_settler_rejects_the_completion() {
        let (settler, completion) = IntentCompletion::channel();
        drop(settler);
        assert!(matches!(
            completion.state(),
            IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
        ));
        assert!(matches!(
            runtime().block_on(completion.settled()),
            IntentState::Rejected { .. }
        ));
    }

    #[test]
    fn a_completion_resolved_pending_reads_rejected() {
        let completion = IntentCompletion::resolved(IntentState::Pending);
        assert!(completion.is_settled());
        assert!(matches!(
            completion.state(),
            IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
        ));
        assert_eq!(completion, completion.clone());
        assert!(matches!(
            runtime().block_on(completion.settled()),
            IntentState::Rejected { .. }
        ));
    }

    #[test]
    fn settling_to_pending_rejects_the_completion() {
        let (settler, completion) = IntentCompletion::channel();
        settler.settle(IntentState::Pending);
        assert!(completion.is_settled());
        assert!(matches!(
            completion.state(),
            IntentState::Rejected { error } if error.kind == TableErrorKind::InvalidSource
        ));
    }

    #[test]
    fn completions_compare_by_channel_then_by_settled_state() {
        let (settler, pending) = IntentCompletion::channel();
        assert_eq!(pending, pending.clone());
        assert_ne!(pending, IntentCompletion::resolved(IntentState::Committed));
        let (_other_settler, other_pending) = IntentCompletion::channel();
        assert_ne!(pending, other_pending);
        settler.settle(IntentState::Committed);
        assert_eq!(pending, IntentCompletion::resolved(IntentState::Committed));
        assert_ne!(
            pending,
            IntentCompletion::resolved(IntentState::Superseded { by: token(9) })
        );
    }

    #[test]
    fn receipts_expose_token_acceptance_and_completion() {
        let committed = IntentReceipt::committed(token(3));
        assert_eq!(committed.token(), token(3));
        assert!(committed.is_accepted());
        assert_eq!(
            committed.completion().map(IntentCompletion::state),
            Some(IntentState::Committed)
        );
        let rejected = IntentReceipt::rejected(token(4), TableDataError::invalid("no"));
        assert_eq!(rejected.token(), token(4));
        assert!(!rejected.is_accepted());
        assert!(rejected.completion().is_none());
    }

    #[test]
    fn a_pending_receipt_equals_a_committed_one_only_after_it_commits() {
        let (settler, completion) = IntentCompletion::channel();
        let pending = IntentReceipt::Accepted {
            token: token(5),
            completion,
        };
        assert_ne!(pending, IntentReceipt::committed(token(5)));
        settler.settle(IntentState::Committed);
        assert_eq!(pending, IntentReceipt::committed(token(5)));
    }
}
