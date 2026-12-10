//! The session file: windows by role, each with its placements and its
//! remembered view values, loaded entry by entry.

use std::collections::BTreeMap;

use kui_persist::Persisted;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::placement::Placements;

/// The session: every window role's placements and remembered values.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct SessionFile {
    /// By role: `"main"` for an app's one window.
    pub windows: BTreeMap<String, WindowSession>,
    /// The roles, in the order their windows open.
    pub order: Vec<String>,
    /// Fields this build does not know, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Persisted for SessionFile {
    const NAME: &'static str = "session";
    const VERSION: u32 = 1;
}

impl SessionFile {
    /// The role's window, if the session has one.
    pub fn window(&self, role: &str) -> Option<&WindowSession> {
        self.windows.get(role)
    }

    /// The role's window, added (and put last in [`Self::order`]) if new.
    pub fn window_mut(&mut self, role: &str) -> &mut WindowSession {
        if !self.order.iter().any(|r| r == role) {
            self.order.push(role.to_owned());
        }
        self.windows.entry(role.to_owned()).or_default()
    }
}

impl<'de> Deserialize<'de> for SessionFile {
    /// Entry by entry: a window, or a role in `order`, that does not parse
    /// is skipped.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Map::deserialize(deserializer)?;
        let windows = match map.remove("windows") {
            Some(Value::Object(windows)) => entries(windows),
            _ => BTreeMap::new(),
        };
        let order = match map.remove("order") {
            Some(Value::Array(order)) => order
                .into_iter()
                .filter_map(|role| match role {
                    Value::String(role) => Some(role),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        Ok(Self {
            windows,
            order,
            extra: map,
        })
    }
}

/// One window role's session.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct WindowSession {
    /// Where the window was, per display set.
    pub placements: Placements,
    /// The app's version of what its remembered keys mean: values saved
    /// under another epoch are dropped at launch.
    pub epoch: u32,
    /// Remembered view values by entry name (a key, or `key/<sub>`): JSON
    /// numbers, booleans, or `{"row": n, "within": x}`.
    pub remember: BTreeMap<String, Value>,
    /// Fields this build does not know, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl<'de> Deserialize<'de> for WindowSession {
    /// Entry by entry: a remembered value that is not a number, a boolean
    /// or a row position is skipped, and a bad `placements` or `epoch`
    /// reads as none.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Map::deserialize(deserializer)?;
        let placements = map
            .remove("placements")
            .and_then(|placements| serde_json::from_value(placements).ok())
            .unwrap_or_default();
        let epoch = map
            .remove("epoch")
            .and_then(|epoch| serde_json::from_value(epoch).ok())
            .unwrap_or_default();
        let remember = match map.remove("remember") {
            Some(Value::Object(remember)) => remember
                .into_iter()
                .filter(|(_, value)| remembered(value))
                .collect(),
            _ => BTreeMap::new(),
        };
        Ok(Self {
            placements,
            epoch,
            remember,
            extra: map,
        })
    }
}

/// Whether `value` is a remembered value: a number, a boolean, or a row
/// position `{"row": n, "within": x}` (`n` fits a `u32`).
fn remembered(value: &Value) -> bool {
    match value {
        Value::Bool(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        Value::Object(position) => {
            position.len() == 2
                && position
                    .get("row")
                    .and_then(Value::as_u64)
                    .is_some_and(|row| u32::try_from(row).is_ok())
                && position
                    .get("within")
                    .and_then(Value::as_f64)
                    .is_some_and(f64::is_finite)
        }
        _ => false,
    }
}

/// The entries of `map` that parse as `T`; the rest are skipped.
pub(crate) fn entries<K: From<String> + Ord, T: DeserializeOwned>(
    map: Map<String, Value>,
) -> BTreeMap<K, T> {
    map.into_iter()
        .filter_map(|(key, value)| Some((K::from(key), serde_json::from_value(value).ok()?)))
        .collect()
}
