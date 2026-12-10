//! The file's envelope: written by hand around the value, read in one pass.

use std::fmt;
use std::io;
use std::marker::PhantomData;

use serde::de::{self, DeserializeOwned, DeserializeSeed, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::ser::{Formatter, PrettyFormatter};

/// The envelope's own format, `kui_persist` in the file.
pub(crate) const FORMAT: u32 = 1;

/// Writes the envelope of `value` into `out` (cleared first) and returns
/// where its `data` starts: everything from there on depends only on the
/// value, not on the time written.
///
/// Pretty output indents by two spaces with `data` one level in, as
/// `serde_json::to_writer_pretty` would lay out the whole envelope.
pub(crate) fn encode<T: Serialize>(
    value: &T,
    name: &str,
    version: u32,
    written_unix: u64,
    pretty: bool,
    out: &mut Vec<u8>,
) -> serde_json::Result<usize> {
    out.clear();
    let (open, sep, close): (&[u8], &[u8], &[u8]) = if pretty {
        (b"{\n  ", b",\n  ", b"\n}\n")
    } else {
        (b"{", b",", b"}")
    };
    let colon: &[u8] = if pretty { b": " } else { b":" };
    out.extend_from_slice(open);
    out.extend_from_slice(b"\"kui_persist\"");
    out.extend_from_slice(colon);
    write_number(out, u64::from(FORMAT));
    out.extend_from_slice(sep);
    out.extend_from_slice(b"\"name\"");
    out.extend_from_slice(colon);
    serde_json::to_writer(&mut *out, name)?;
    out.extend_from_slice(sep);
    out.extend_from_slice(b"\"version\"");
    out.extend_from_slice(colon);
    write_number(out, u64::from(version));
    out.extend_from_slice(sep);
    out.extend_from_slice(b"\"written_unix\"");
    out.extend_from_slice(colon);
    write_number(out, written_unix);
    out.extend_from_slice(sep);
    out.extend_from_slice(b"\"data\"");
    out.extend_from_slice(colon);
    let data = out.len();
    if pretty {
        // One level in: opening an object on a sink moves the formatter's
        // indent to the envelope's own depth.
        let mut formatter = PrettyFormatter::new();
        formatter
            .begin_object(&mut io::sink())
            .map_err(serde_json::Error::io)?;
        let mut serializer = serde_json::Serializer::with_formatter(&mut *out, formatter);
        value.serialize(&mut serializer)?;
    } else {
        serde_json::to_writer(&mut *out, value)?;
    }
    out.extend_from_slice(close);
    Ok(data)
}

fn write_number(out: &mut Vec<u8>, n: u64) {
    use std::io::Write as _;
    // Writing into a Vec cannot fail.
    let _ = write!(out, "{n}");
}

/// What a file holds, by its version against the build's.
pub(crate) enum Decoded<T> {
    /// The build's version: the value itself.
    Current(T),
    /// An older version, with its stored value still to migrate.
    Older { from: u32, data: Value },
    /// A newer build's file (a higher version, or a newer envelope).
    Newer { version: u32 },
}

/// Why a file could not be read as an envelope of this store.
#[derive(Debug)]
pub(crate) struct DecodeError(String);

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<serde_json::Error> for DecodeError {
    fn from(e: serde_json::Error) -> Self {
        Self(e.to_string())
    }
}

/// Reads `bytes` as the envelope of the store named `name` at `version`.
/// A file at `version` deserializes its `data` straight into `T`, with no
/// `Value` in between; any other keeps the `data` as a `Value`.
pub(crate) fn decode<T: DeserializeOwned>(
    bytes: &[u8],
    name: &str,
    version: u32,
) -> Result<Decoded<T>, DecodeError> {
    let mut de = serde_json::Deserializer::from_slice(bytes);
    let decoded = EnvelopeSeed {
        name,
        version,
        value: PhantomData,
    }
    .deserialize(&mut de)?;
    de.end()?;
    decoded
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "snake_case")]
enum Field {
    KuiPersist,
    Name,
    Version,
    WrittenUnix,
    Data,
    #[serde(other)]
    Other,
}

/// The stored value as read: typed when the version was known to match
/// before `data` came, else a `Value`; skipped when the file is known to be
/// a newer build's.
enum Data<T> {
    Typed(T),
    Raw(Value),
    Skipped,
}

struct EnvelopeSeed<'a, T> {
    name: &'a str,
    version: u32,
    value: PhantomData<fn() -> T>,
}

impl<'de, T: DeserializeOwned> DeserializeSeed<'de> for EnvelopeSeed<'_, T> {
    type Value = Result<Decoded<T>, DecodeError>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de, T: DeserializeOwned> Visitor<'de> for EnvelopeSeed<'_, T> {
    type Value = Result<Decoded<T>, DecodeError>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a kui-persist envelope")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut format: Option<u32> = None;
        let mut name: Option<String> = None;
        let mut version: Option<u32> = None;
        let mut written = false;
        let mut data: Option<Data<T>> = None;
        while let Some(field) = map.next_key::<Field>()? {
            match field {
                Field::KuiPersist => set_once(&mut format, map.next_value()?, "kui_persist")?,
                Field::Name => set_once(&mut name, map.next_value()?, "name")?,
                Field::Version => set_once(&mut version, map.next_value()?, "version")?,
                Field::WrittenUnix => {
                    if written {
                        return Err(de::Error::duplicate_field("written_unix"));
                    }
                    written = true;
                    // Informational: a hand edit that breaks it costs nothing.
                    map.next_value::<IgnoredAny>()?;
                }
                Field::Data => {
                    if data.is_some() {
                        return Err(de::Error::duplicate_field("data"));
                    }
                    let newer = format.is_some_and(|f| f > FORMAT)
                        || version.is_some_and(|v| v > self.version);
                    let current = format == Some(FORMAT) && version == Some(self.version);
                    data = Some(if newer {
                        map.next_value::<IgnoredAny>()?;
                        Data::Skipped
                    } else if current {
                        Data::Typed(map.next_value()?)
                    } else {
                        Data::Raw(map.next_value()?)
                    });
                }
                Field::Other => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        // A newer envelope may lay itself out differently: past its format
        // number nothing else is required of it.
        let format = format.ok_or_else(|| de::Error::missing_field("kui_persist"))?;
        if format > FORMAT {
            return Ok(Ok(Decoded::Newer {
                version: version.unwrap_or(0),
            }));
        }
        if format == 0 {
            return Ok(Err(DecodeError("the envelope's format is 0".to_owned())));
        }
        let name = name.ok_or_else(|| de::Error::missing_field("name"))?;
        let version = version.ok_or_else(|| de::Error::missing_field("version"))?;
        if version > self.version {
            return Ok(Ok(Decoded::Newer { version }));
        }
        let data = data.ok_or_else(|| de::Error::missing_field("data"))?;
        if name != self.name {
            return Ok(Err(DecodeError(format!(
                "the file is named {name:?}, the store {:?}",
                self.name
            ))));
        }
        if version == 0 {
            return Ok(Err(DecodeError("the file's version is 0".to_owned())));
        }
        Ok(Ok(match data {
            Data::Typed(value) => Decoded::Current(value),
            Data::Raw(data) if version == self.version => match T::deserialize(data) {
                Ok(value) => Decoded::Current(value),
                Err(e) => return Ok(Err(e.into())),
            },
            Data::Raw(data) => Decoded::Older {
                from: version,
                data,
            },
            // Skipped only when the file is newer, which returned above.
            Data::Skipped => Decoded::Newer { version },
        }))
    }
}

fn set_once<V, E: de::Error>(slot: &mut Option<V>, value: V, field: &'static str) -> Result<(), E> {
    if slot.is_some() {
        return Err(E::duplicate_field(field));
    }
    *slot = Some(value);
    Ok(())
}
