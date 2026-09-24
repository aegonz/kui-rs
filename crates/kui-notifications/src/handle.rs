//! Handle returned by [`ToastCenter::present`](crate::ToastCenter::present).

use std::sync::Weak;

use crate::center::ToastCenterInner;
use crate::id::ToastId;

/// Cancellable handle to an active toast.
///
/// `Clone`able. Holding a handle does **not** keep the toast alive — when the
/// last handle is dropped without calling [`Self::dismiss`], the toast still
/// auto-dismisses or persists according to its
/// [`ToastDuration`](crate::ToastDuration). This matches sonner / SwiftUI
/// alert presentation semantics.
#[derive(Clone)]
pub struct ToastHandle {
    id: ToastId,
    center: Weak<ToastCenterInner>,
}

impl ToastHandle {
    pub(crate) fn new(id: ToastId, center: Weak<ToastCenterInner>) -> Self {
        Self { id, center }
    }

    /// The toast id this handle refers to.
    #[inline]
    #[must_use]
    pub fn id(&self) -> ToastId {
        self.id
    }

    /// Programmatically dismiss the toast. No-op if the center is gone.
    pub fn dismiss(&self) {
        if let Some(center) = self.center.upgrade() {
            ToastCenterInner::dismiss(&center, self.id);
        }
    }
}

impl std::fmt::Debug for ToastHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastHandle").field("id", &self.id).finish()
    }
}
