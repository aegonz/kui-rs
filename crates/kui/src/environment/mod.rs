//! Environment system for component styling.
//!
//! The environment provides a way to pass values down the component tree
//! without explicit prop drilling. It's similar to React's Context or
//! SwiftUI's Environment.
//!
//! # Key Concepts
//!
//! - **Environment**: A type-erased container that holds values by their `TypeId`
//! - **Inheritance**: Child environments inherit from parents, allowing overrides
//!
//! Themes are app-owned. The framework exposes the [`KuiControlTheme`] trait
//! and the generic [`ThemeController`] so apps can provide their own theme
//! types and install them into the environment.

mod control_size;
mod styling;
mod theming;

pub use control_size::{ControlSize, Density};
pub use styling::{
    EnvFont, EnvFontFamily, EnvFontItalic, EnvFontSize, EnvFontWeight, ForegroundColor, LineLimit,
    MinimumScaleFactor, Tint, TruncationMode,
};
pub use theming::{
    AnyThemeController, ControlContentStyle, KuiControlTheme, SystemColorScheme, ThemeController,
    ThemeMode, ThemeResolver, ThemeSelection, ThemeSignalHandle,
};

use rustc_hash::FxHashMap;
use std::any::{Any, TypeId};
use std::sync::Arc;

/// A type-erased container for environment values.
///
/// Environment provides dependency injection for the component tree.
/// Values are stored by their `TypeId` and can be retrieved with
/// type-safe accessors.
///
/// # Inheritance
///
/// Environments form a chain through the `parent` field. When looking
/// up a value, if it's not found in the current environment, the lookup
/// continues to the parent.
///
/// ```text
/// Root Environment
///   └── AppTheme (app-owned)
///       │
///       ▼
/// Child Environment
///   └── (inherits AppTheme)
///   └── CustomValue (local override)
/// ```
#[derive(Default)]
pub struct Environment {
    /// Local values in this environment.
    values: FxHashMap<TypeId, Arc<dyn Any + Send + Sync>>,
    /// Parent environment for inheritance.
    parent: Option<Arc<Environment>>,
}

impl Clone for Environment {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            values: self.values.clone(),
            parent: self.parent.clone(),
        }
    }

    /// Reuse `self`'s existing `values` HashMap capacity instead of
    /// reallocating. Phase 3 Step 4 (`plans/i-need-you-to-functional-moon.md`):
    /// `RenderContext::set_environment` calls this every frame, and the
    /// default `clone_from` (which is `*self = source.clone()`) was the
    /// one remaining allocation on the steady-state render path.
    #[inline]
    fn clone_from(&mut self, source: &Self) {
        self.values.clear();
        self.values.reserve(source.values.len());
        for (k, v) in &source.values {
            self.values.insert(*k, Arc::clone(v));
        }
        self.parent.clone_from(&source.parent);
    }
}

impl Environment {
    /// Create a new empty environment.
    #[inline]
    pub fn new() -> Self {
        Self {
            values: FxHashMap::default(),
            parent: None,
        }
    }

    /// Insert a value into the environment.
    ///
    /// The value is stored by its `TypeId`. If a value of the same type
    /// already exists, it is replaced.
    #[inline]
    pub fn insert<T: Send + Sync + 'static>(&mut self, value: T) {
        self.values.insert(TypeId::of::<T>(), Arc::new(value));
    }

    /// Insert a pre-constructed `Arc<dyn Any + Send + Sync>` keyed by its
    /// runtime [`TypeId`]. Useful when the caller owns the `Arc` already
    /// and wants to share it across multiple environments — for example
    /// the application-level installers that propagate a single
    /// service into every window's environment.
    #[inline]
    pub fn insert_dyn(&mut self, type_id: TypeId, value: Arc<dyn Any + Send + Sync>) {
        self.values.insert(type_id, value);
    }

    /// Get a reference to a value in the environment.
    ///
    /// Looks up by type, checking this environment first, then
    /// walking up the parent chain.
    #[inline]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<&T> {
        let type_id = TypeId::of::<T>();

        // Check local values first
        if let Some(value) = self.values.get(&type_id) {
            return value.downcast_ref::<T>();
        }

        // Check parent chain
        if let Some(parent) = &self.parent {
            return parent.get::<T>();
        }

        None
    }

    /// Check if a value of the given type exists.
    #[inline]
    pub fn contains<T: Send + Sync + 'static>(&self) -> bool {
        self.get::<T>().is_some()
    }

    /// Remove a value from this environment (not parents).
    #[inline]
    pub fn remove<T: Send + Sync + 'static>(&mut self) -> bool {
        self.values.remove(&TypeId::of::<T>()).is_some()
    }

    /// Create a child environment that inherits from this one.
    ///
    /// The child can access all values from this environment
    /// and can override them with local values.
    #[inline]
    pub fn child(&self) -> Self {
        Self {
            values: FxHashMap::default(),
            parent: Some(Arc::new(self.clone())),
        }
    }

    /// Create a child environment from an Arc parent.
    ///
    /// More efficient when you already have an `Arc<Environment>`.
    #[inline]
    pub fn child_from_arc(parent: Arc<Environment>) -> Self {
        Self {
            values: FxHashMap::default(),
            parent: Some(parent),
        }
    }

    /// Get a concrete app-owned theme from the environment.
    #[inline]
    pub fn app_theme<T: Send + Sync + 'static>(&self) -> Option<&T> {
        self.get::<T>()
    }

    /// Get KUI built-in control theme defaults, if the app installed them.
    #[inline]
    pub fn control_theme(&self) -> Option<&Arc<dyn KuiControlTheme>> {
        self.get::<Arc<dyn KuiControlTheme>>()
    }

    /// Check if this environment has a parent.
    #[inline]
    pub fn has_parent(&self) -> bool {
        self.parent.is_some()
    }

    /// Get the number of values in this environment (not including parents).
    #[inline]
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Check if this environment is empty (not including parents).
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Clear all local values (does not affect parents).
    #[inline]
    pub fn clear(&mut self) {
        self.values.clear();
    }

    /// Content-based identity fingerprint over this environment's locally
    /// stored values and parent chain.
    ///
    /// Walks `self.values` and combines each entry's `TypeId` with the
    /// `Arc::as_ptr` of its stored value, plus `Arc::as_ptr` of the parent
    /// link. Two environments that share the same set of `Arc`-backed
    /// values (in any order) and the same parent `Arc` produce the same
    /// fingerprint, because `Arc::clone` preserves the underlying pointer.
    ///
    /// The combination is XOR-based so that hash-map iteration order does
    /// not perturb the result. The cost is O(N) in the number of locally
    /// stored values, plus one parent-pointer hash; for typical
    /// environments (a handful of values) this is a few dozen nanoseconds.
    ///
    /// Suitable for use as a cache key whose invalidation criterion is
    /// "the underlying `Arc`-backed values changed identity". Not suitable
    /// when an upstream caller mutates the inner value through interior
    /// mutability without swapping the `Arc` — but the framework's own
    /// environment plumbing (`set_environment` via `clone_from`,
    /// `child`/`child_from_arc`) preserves Arc identity, so this hash is a
    /// good match for invalidating Element-level caches keyed on the
    /// inherited environment.
    #[must_use]
    pub fn content_fingerprint(&self) -> u64 {
        use rustc_hash::FxHasher;
        use std::hash::{Hash, Hasher};

        let mut acc: u64 = 0;
        for (type_id, value) in &self.values {
            let mut h = FxHasher::default();
            type_id.hash(&mut h);
            (Arc::as_ptr(value).cast::<()>() as usize).hash(&mut h);
            acc ^= h.finish();
        }
        if let Some(parent) = &self.parent {
            let mut h = FxHasher::default();
            // Mix in a sentinel so an empty environment with a parent does
            // not collide with one that has a same-valued entry whose hash
            // happens to be zero.
            0xA5A5_5A5A_u64.hash(&mut h);
            (Arc::as_ptr(parent).cast::<()>() as usize).hash(&mut h);
            acc ^= h.finish();
        }
        acc
    }
}

/// Identity-stable cache for the child environment an env-scoping
/// element injects (audit C-022).
///
/// Env-scoping elements (`StylingScope`, `FontScope`,
/// `AnimationPolicyProvider`, `ThemeProvider`) build
/// `parent.child() + insert(value)` inside `Element::render`, which runs
/// on every produced frame's paint walk. Minting fresh `Arc`s each call
/// changes [`Environment::content_fingerprint`] for the whole subtree,
/// so every fingerprint-keyed cache below the scope misses every frame —
/// SwiftUI's environment over-invalidation mistake. This cache reuses
/// the built child environment while the parent's fingerprint and the
/// scope's value generation are unchanged; the returned clone shares the
/// cached `Arc`s, so its fingerprint is identical across frames and
/// downstream caches can hit.
#[derive(Debug, Default)]
pub struct ScopedEnvCache {
    slot: parking_lot::Mutex<Option<CachedScopedEnv>>,
}

#[derive(Debug)]
struct CachedScopedEnv {
    parent_fingerprint: u64,
    value_generation: u64,
    env: Environment,
}

impl ScopedEnvCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the cached child environment, rebuilding it via `build`
    /// only when the parent's content fingerprint or the scope's
    /// `value_generation` moved. Callers bump the generation whenever
    /// the injected value actually changes (scopes detect this in
    /// their rebuild; `ThemeProvider` uses the controller's live
    /// `revision()`).
    pub fn get_or_build(
        &self,
        parent: &Environment,
        value_generation: u64,
        build: impl FnOnce(&Environment) -> Environment,
    ) -> Environment {
        let parent_fingerprint = parent.content_fingerprint();
        let mut slot = self.slot.lock();
        if let Some(cached) = slot.as_ref()
            && cached.parent_fingerprint == parent_fingerprint
            && cached.value_generation == value_generation
        {
            return cached.env.clone();
        }
        let env = build(parent);
        *slot = Some(CachedScopedEnv {
            parent_fingerprint,
            value_generation,
            env: env.clone(),
        });
        env
    }
}

impl std::fmt::Debug for Environment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Environment")
            .field("local_values", &self.values.len())
            .field("has_parent", &self.parent.is_some())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct TestValue {
        data: i32,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct AnotherValue {
        text: String,
    }

    #[test]
    fn test_environment_new() {
        let env = Environment::new();
        assert!(env.is_empty());
        assert!(!env.has_parent());
    }

    #[test]
    fn test_environment_default() {
        let env = Environment::default();
        assert!(env.is_empty());
    }

    #[test]
    fn test_environment_insert_and_get() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 42 });

        let value = env.get::<TestValue>();
        assert!(value.is_some());
        assert_eq!(value.unwrap().data, 42);
    }

    #[test]
    fn test_environment_get_missing() {
        let env = Environment::new();
        let value = env.get::<TestValue>();
        assert!(value.is_none());
    }

    #[test]
    fn test_environment_contains() {
        let mut env = Environment::new();
        assert!(!env.contains::<TestValue>());

        env.insert(TestValue { data: 1 });
        assert!(env.contains::<TestValue>());
    }

    #[test]
    fn test_environment_remove() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 1 });
        assert!(env.contains::<TestValue>());

        let removed = env.remove::<TestValue>();
        assert!(removed);
        assert!(!env.contains::<TestValue>());
    }

    #[test]
    fn test_environment_remove_missing() {
        let mut env = Environment::new();
        let removed = env.remove::<TestValue>();
        assert!(!removed);
    }

    #[test]
    fn test_environment_replace_value() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 1 });
        env.insert(TestValue { data: 2 });

        let value = env.get::<TestValue>().unwrap();
        assert_eq!(value.data, 2);
    }

    #[test]
    fn test_environment_multiple_types() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 42 });
        env.insert(AnotherValue {
            text: "hello".into(),
        });

        assert_eq!(env.get::<TestValue>().unwrap().data, 42);
        assert_eq!(env.get::<AnotherValue>().unwrap().text, "hello");
        assert_eq!(env.len(), 2);
    }

    #[test]
    fn test_environment_child_inherits() {
        let mut parent = Environment::new();
        parent.insert(TestValue { data: 100 });

        let child = parent.child();
        assert!(child.has_parent());

        // Child can access parent's value
        let value = child.get::<TestValue>();
        assert!(value.is_some());
        assert_eq!(value.unwrap().data, 100);
    }

    #[test]
    fn test_environment_child_override() {
        let mut parent = Environment::new();
        parent.insert(TestValue { data: 100 });

        let mut child = parent.child();
        child.insert(TestValue { data: 200 });

        // Child sees its own value
        assert_eq!(child.get::<TestValue>().unwrap().data, 200);
        // Parent still has original
        assert_eq!(parent.get::<TestValue>().unwrap().data, 100);
    }

    #[test]
    fn test_environment_deep_inheritance() {
        let mut root = Environment::new();
        root.insert(TestValue { data: 1 });

        let child1 = root.child();
        let child2 = child1.child();
        let child3 = child2.child();

        // Deep child can access root value
        assert_eq!(child3.get::<TestValue>().unwrap().data, 1);
    }

    #[test]
    fn test_environment_child_from_arc() {
        let mut parent = Environment::new();
        parent.insert(TestValue { data: 50 });
        let parent_arc = Arc::new(parent);

        let child = Environment::child_from_arc(parent_arc);
        assert_eq!(child.get::<TestValue>().unwrap().data, 50);
    }

    #[test]
    fn test_environment_insert_dyn() {
        let mut env = Environment::new();
        let value: Arc<dyn Any + Send + Sync> = Arc::new(TestValue { data: 99 });
        env.insert_dyn(TypeId::of::<TestValue>(), value);
        assert_eq!(env.get::<TestValue>().unwrap().data, 99);
    }

    #[test]
    fn test_environment_clear() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 1 });
        env.insert(AnotherValue {
            text: "test".into(),
        });
        assert_eq!(env.len(), 2);

        env.clear();
        assert!(env.is_empty());
    }

    #[test]
    fn test_environment_debug() {
        let mut env = Environment::new();
        env.insert(TestValue { data: 1 });

        let debug_str = format!("{:?}", env);
        assert!(debug_str.contains("Environment"));
        assert!(debug_str.contains("local_values"));
    }

    #[test]
    fn content_fingerprint_is_zero_for_empty_environment() {
        let env = Environment::new();
        assert_eq!(env.content_fingerprint(), 0);
    }

    #[test]
    fn content_fingerprint_differs_when_values_differ() {
        let mut a = Environment::new();
        a.insert(TestValue { data: 1 });
        let mut b = Environment::new();
        b.insert(TestValue { data: 2 });
        assert_ne!(a.content_fingerprint(), b.content_fingerprint());
    }

    #[test]
    fn content_fingerprint_matches_clone_chain() {
        // `Environment::clone` preserves the inner `Arc<dyn Any>` pointer
        // for every value, so a fresh clone of an environment has the
        // same fingerprint as the original. This is the contract the
        // per-element environment caches rely on.
        let mut original = Environment::new();
        original.insert(TestValue { data: 7 });
        original.insert(AnotherValue { text: "x".into() });
        let cloned = original.clone();
        assert_eq!(original.content_fingerprint(), cloned.content_fingerprint());
    }

    #[test]
    fn content_fingerprint_matches_clone_from() {
        let mut original = Environment::new();
        original.insert(TestValue { data: 9 });
        let mut target = Environment::new();
        target.clone_from(&original);
        assert_eq!(original.content_fingerprint(), target.content_fingerprint());
    }

    #[test]
    fn content_fingerprint_changes_when_parent_arc_changes() {
        // Two child envs with the same local values but different parent
        // identities must produce different fingerprints.
        let mut p1 = Environment::new();
        p1.insert(TestValue { data: 1 });
        let mut p2 = Environment::new();
        p2.insert(TestValue { data: 1 });
        let c1 = p1.child();
        let c2 = p2.child();
        assert_ne!(c1.content_fingerprint(), c2.content_fingerprint());
    }
}
