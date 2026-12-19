//! The session file: windows by role, each with its placements and its
//! remembered view values, loaded entry by entry.

use std::collections::BTreeMap;

use kui_persist::Persisted;
use kui_types::Remembered;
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
    /// Does not allocate when the role is already in [`Self::order`] and
    /// [`Self::windows`].
    pub fn window_mut(&mut self, role: &str) -> &mut WindowSession {
        if !self.order.iter().any(|r| r == role) {
            self.order.push(role.to_owned());
        }
        if self.windows.contains_key(role) {
            return self
                .windows
                .get_mut(role)
                .expect("the role's window is present");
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
    /// The last run that claimed each remembered value, by entry name: at
    /// the window's cap, the value claimed longest ago gives its place to a
    /// new one.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub remember_seen: BTreeMap<String, u32>,
    /// The window's last run that remembered a value: a run's number is
    /// the last one's plus one.
    #[serde(skip_serializing_if = "is_zero")]
    pub runs: u32,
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
                .filter(|(_, value)| remembered(value).is_some())
                .collect(),
            _ => BTreeMap::new(),
        };
        let mut remember_seen: BTreeMap<String, u32> = match map.remove("remember_seen") {
            Some(Value::Object(seen)) => entries(seen),
            _ => BTreeMap::new(),
        };
        // A last claim whose value is gone (or was skipped) goes too.
        remember_seen.retain(|name, _| remember.contains_key(name));
        let runs = map
            .remove("runs")
            .and_then(|runs| serde_json::from_value(runs).ok())
            .unwrap_or_default();
        Ok(Self {
            placements,
            epoch,
            remember,
            remember_seen,
            runs,
            extra: map,
        })
    }
}

impl WindowSession {
    /// The window's remembered values: each entry's key, sub-index, value
    /// and last claim (0 when none was saved), in name order. An entry
    /// whose name is not a key or `key/<sub>` (`sub` from 1, written
    /// plainly) is skipped.
    pub fn remembered(&self) -> impl Iterator<Item = (&str, u16, Remembered, u32)> {
        self.remember.iter().filter_map(|(name, value)| {
            let (key, sub) = entry_name(name)?;
            let seen = self.remember_seen.get(name).copied().unwrap_or_default();
            Some((key, sub, remembered(value)?, seen))
        })
    }

    /// `key`'s value `sub` to `value`, last claimed in run `seen`; `None`
    /// forgets it. A value that is not finite (no JSON form) is ignored:
    /// the one held stays. A value already held is replaced in place without
    /// allocating for keys up to 250 bytes (any length for `sub == 0`).
    pub fn set_remembered(&mut self, key: &str, sub: u16, value: Option<Remembered>, seen: u32) {
        let Some(value) = value else {
            with_entry_name(key, sub, |name| {
                self.remember.remove(name);
                self.remember_seen.remove(name);
            });
            return;
        };
        if !value.is_finite() {
            return;
        }
        with_entry_name(key, sub, |name| {
            if let Some(held) = self.remember.get_mut(name) {
                if !update_value(held, value) {
                    return;
                }
            } else {
                let Some(encoded) = to_value(value) else {
                    return;
                };
                self.remember.insert(name.to_owned(), encoded);
            }
            if let Some(held) = self.remember_seen.get_mut(name) {
                *held = seen;
            } else {
                self.remember_seen.insert(name.to_owned(), seen);
            }
        });
    }

    /// Every remembered value forgotten (the app's epoch changed).
    pub fn forget_remembered(&mut self) {
        self.remember.clear();
        self.remember_seen.clear();
    }
}

/// Stack buffer size for formatting `key/<sub>` without a heap allocation:
/// holds any key up to 250 bytes plus `/` and five decimal digits of `u16`.
const STACK_NAME: usize = 256;

/// Writes `sub` in base 10 into `buf` and returns the ASCII digit slice.
fn write_u16(mut sub: u16, buf: &mut [u8; 5]) -> &[u8] {
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (sub % 10) as u8;
        sub /= 10;
        if sub == 0 {
            return &buf[i..];
        }
    }
}

/// Calls `f` with the entry name of `key`'s value `sub`: `key` for 0, and
/// `key/<sub>` otherwise. Uses a stack buffer whenever the name fits in
/// [`STACK_NAME`] bytes, avoiding heap allocation for lookups, updates and
/// removals.
fn with_entry_name<R>(key: &str, sub: u16, f: impl FnOnce(&str) -> R) -> R {
    if sub == 0 {
        return f(key);
    }
    let mut digits = [0_u8; 5];
    let digits = write_u16(sub, &mut digits);
    let len = key.len().saturating_add(1).saturating_add(digits.len());
    if len <= STACK_NAME {
        let mut buf = [0_u8; STACK_NAME];
        buf[..key.len()].copy_from_slice(key.as_bytes());
        buf[key.len()] = b'/';
        buf[key.len() + 1..len].copy_from_slice(digits);
        let name = std::str::from_utf8(&buf[..len])
            .expect("UTF-8 key followed by '/' and ASCII digits is UTF-8");
        return f(name);
    }
    let mut owned = String::with_capacity(key.len() + 1 + digits.len());
    owned.push_str(key);
    owned.push('/');
    owned.push_str(std::str::from_utf8(digits).expect("ASCII digits are UTF-8"));
    f(&owned)
}

/// The key and sub-index an entry name stands for, when it is one
/// [`with_entry_name`] writes.
fn entry_name(name: &str) -> Option<(&str, u16)> {
    let (key, sub) = match name.split_once('/') {
        None => (name, 0),
        Some((key, tail)) => {
            let sub: u16 = tail.parse().ok()?;
            let mut digits = [0_u8; 5];
            // One spelling per entry: no "/0", no leading zero or sign.
            (sub != 0 && write_u16(sub, &mut digits) == tail.as_bytes()).then_some((key, sub))?
        }
    };
    (!key.is_empty()).then_some((key, sub))
}

/// `value` as a remembered value: a JSON integer that fits an `i64` is an
/// [`Int`](Remembered::Int), any other finite number a
/// [`Num`](Remembered::Num), a boolean a [`Bool`](Remembered::Bool), and
/// `{"row": n, "within": x}` (`n` fits a `u32`, `x` a finite `f32`) a
/// [`Row`](Remembered::Row).
fn remembered(value: &Value) -> Option<Remembered> {
    let value = match value {
        Value::Bool(flag) => Remembered::Bool(*flag),
        Value::Number(n) => n.as_i64().map_or_else(
            || Remembered::Num(n.as_f64().unwrap_or(f64::NAN)),
            Remembered::Int,
        ),
        Value::Object(position) if position.len() == 2 => Remembered::Row {
            row: u32::try_from(position.get("row")?.as_u64()?).ok()?,
            within: position.get("within")?.as_f64()? as f32,
        },
        _ => return None,
    };
    value.is_finite().then_some(value)
}

/// Replaces `held` with `value` in place when possible, returning `false`
/// (leaving `held` untouched) if `value` has no finite JSON form. Updating
/// an existing [`Remembered::Row`] reuses its JSON object map without
/// allocating.
fn update_value(held: &mut Value, value: Remembered) -> bool {
    if !value.is_finite() {
        return false;
    }
    match value {
        Remembered::Num(number) => {
            let Some(number) = serde_json::Number::from_f64(number) else {
                return false;
            };
            *held = Value::Number(number);
        }
        Remembered::Int(number) => *held = Value::Number(number.into()),
        Remembered::Bool(flag) => *held = Value::Bool(flag),
        Remembered::Row { row, within } => {
            let Some(within_num) = serde_json::Number::from_f64(f64::from(within)) else {
                return false;
            };
            if let Value::Object(map) = held
                && map.len() == 2
                && map.contains_key("row")
                && map.contains_key("within")
            {
                *map.get_mut("row").expect("row key present") = Value::from(row);
                *map.get_mut("within").expect("within key present") = Value::Number(within_num);
            } else {
                *held = row_value(row, within_num);
            }
        }
    }
    true
}

/// The file's form of `value`; `None` when a number in it is not finite.
fn to_value(value: Remembered) -> Option<Value> {
    if !value.is_finite() {
        return None;
    }
    Some(match value {
        Remembered::Num(number) => serde_json::Number::from_f64(number)?.into(),
        Remembered::Int(number) => number.into(),
        Remembered::Bool(flag) => flag.into(),
        Remembered::Row { row, within } => {
            row_value(row, serde_json::Number::from_f64(f64::from(within))?)
        }
    })
}

fn row_value(row: u32, within: serde_json::Number) -> Value {
    let mut map = Map::new();
    map.insert("row".to_owned(), Value::from(row));
    map.insert("within".to_owned(), Value::Number(within));
    Value::Object(map)
}

const fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// The entries of `map` that parse as `T`; the rest are skipped.
pub(crate) fn entries<K: From<String> + Ord, T: DeserializeOwned>(
    map: Map<String, Value>,
) -> BTreeMap<K, T> {
    map.into_iter()
        .filter_map(|(key, value)| Some((K::from(key), serde_json::from_value(value).ok()?)))
        .collect()
}
