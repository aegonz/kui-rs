//! Scene identity used for contextual command routing.

use std::fmt;
use std::sync::Arc;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Stable application-provided identifier for a mounted scene.
///
/// Scene ids are scoped to a KUI window. They are used to decide which
/// `CommandScope::Scene` declarations participate in contextual keyboard
/// command resolution.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SceneId(Arc<str>);

impl SceneId {
    /// Create a scene id from a stable application key.
    pub fn new(id: impl Into<Arc<str>>) -> Self {
        Self(id.into())
    }

    /// Borrow the stable string key.
    #[inline]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SceneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SceneId").field(&self.0).finish()
    }
}

impl fmt::Display for SceneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl From<&str> for SceneId {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for SceneId {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

impl From<Arc<str>> for SceneId {
    fn from(value: Arc<str>) -> Self {
        Self::new(value)
    }
}

impl Serialize for SceneId {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SceneId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        String::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::SceneId;

    #[test]
    fn scene_ids_compare_by_stable_key() {
        let first = SceneId::new("workspace");
        let second = SceneId::new("workspace".to_string());
        let other = SceneId::new("login");

        assert_eq!(first, second);
        assert_ne!(first, other);
        assert_eq!(first.as_str(), "workspace");
    }

    #[test]
    fn scene_ids_support_owned_and_shared_app_keys() {
        let from_string: SceneId = "workspace".to_string().into();
        let from_arc: SceneId = Arc::<str>::from("workspace").into();

        assert_eq!(from_string, from_arc);
        assert_eq!(from_string.to_string(), "workspace");
        assert_eq!(format!("{from_string:?}"), "SceneId(\"workspace\")");
    }

    #[test]
    fn scene_ids_serialize_as_stable_strings() {
        let encoded = serde_json::to_string(&SceneId::new("chart")).unwrap();
        let decoded: SceneId = serde_json::from_str(&encoded).unwrap();

        assert_eq!(encoded, "\"chart\"");
        assert_eq!(decoded, SceneId::new("chart"));
    }
}
