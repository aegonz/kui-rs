//! A property list written as XML, in `plutil -convert xml1`'s exact form.
//!
//! Keys are sorted, each level is one tab deeper, and `&`, `<` and `>` are
//! escaped. The end-to-end test converts a written `Info.plist` with
//! `plutil` and expects the same text back.
//!
//! Keys sort by their bytes. `plutil` sorts by UTF-16 code units, which is
//! the same order for ASCII keys: the template's keys are ASCII, and the
//! metadata reader refuses a pass-through key that is not.

/// One property-list value. Only the kinds an `Info.plist` here needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    String(String),
    Bool(bool),
    Integer(i64),
    Array(Vec<Value>),
    Dict(Vec<Entry>),
}

/// One dictionary entry: a key and its value.
pub type Entry = (String, Value);

impl Value {
    /// A string value.
    pub fn string(text: &str) -> Self {
        Self::String(text.to_owned())
    }
}

/// A dictionary entry.
pub fn entry(key: &str, value: Value) -> Entry {
    (key.to_owned(), value)
}

const HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n";

/// The XML text of a property list whose root is the dictionary `root`.
pub fn to_xml(root: &[Entry]) -> String {
    let mut out = String::from(HEADER);
    write_dict(&mut out, root, 0);
    out.push_str("</plist>\n");
    out
}

/// Appends `text` to `out` with XML's three markup characters escaped.
///
/// The entities are the ones `plutil` writes; quotes need no escape in
/// element content. A control character cannot be written in XML 1.0 at
/// all: the metadata reader refuses it before any text reaches here.
pub fn escape_into(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push('\t');
    }
}

fn write_dict(out: &mut String, entries: &[Entry], depth: usize) {
    let mut sorted: Vec<&Entry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(&b.0));
    debug_assert!(
        sorted.windows(2).all(|pair| pair[0].0 != pair[1].0),
        "a property-list dictionary has one entry per key"
    );
    indent(out, depth);
    out.push_str("<dict>\n");
    for (key, value) in sorted {
        indent(out, depth + 1);
        out.push_str("<key>");
        escape_into(out, key);
        out.push_str("</key>\n");
        write_value(out, value, depth + 1);
    }
    indent(out, depth);
    out.push_str("</dict>\n");
}

fn write_value(out: &mut String, value: &Value, depth: usize) {
    match value {
        Value::String(text) => {
            indent(out, depth);
            out.push_str("<string>");
            escape_into(out, text);
            out.push_str("</string>\n");
        }
        Value::Bool(true) => {
            indent(out, depth);
            out.push_str("<true/>\n");
        }
        Value::Bool(false) => {
            indent(out, depth);
            out.push_str("<false/>\n");
        }
        Value::Integer(number) => {
            indent(out, depth);
            out.push_str("<integer>");
            out.push_str(&number.to_string());
            out.push_str("</integer>\n");
        }
        Value::Array(items) => {
            indent(out, depth);
            out.push_str("<array>\n");
            for item in items {
                write_value(out, item, depth + 1);
            }
            indent(out, depth);
            out.push_str("</array>\n");
        }
        Value::Dict(entries) => write_dict(out, entries, depth),
    }
}

#[cfg(test)]
mod tests {
    use super::{Value, entry, escape_into, to_xml};

    #[test]
    fn escapes_the_three_markup_characters_and_nothing_else() {
        let mut out = String::new();
        escape_into(&mut out, "a & b <c> \"d\" 'e' é");
        assert_eq!(out, "a &amp; b &lt;c&gt; \"d\" 'e' é");
    }

    #[test]
    fn writes_plutils_form_with_keys_sorted() {
        let xml = to_xml(&[
            entry("b", Value::string("x & <y>")),
            entry("a", Value::Bool(true)),
            entry(
                "c",
                Value::Array(vec![Value::Dict(vec![
                    entry("z", Value::string("1")),
                    entry("y", Value::Array(vec![Value::string("s")])),
                ])]),
            ),
            entry("d", Value::Bool(false)),
            entry("e", Value::Integer(-7)),
        ]);
        // The text `plutil -convert xml1` writes for the same dictionary.
        let expected = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">
<plist version=\"1.0\">
<dict>
\t<key>a</key>
\t<true/>
\t<key>b</key>
\t<string>x &amp; &lt;y&gt;</string>
\t<key>c</key>
\t<array>
\t\t<dict>
\t\t\t<key>y</key>
\t\t\t<array>
\t\t\t\t<string>s</string>
\t\t\t</array>
\t\t\t<key>z</key>
\t\t\t<string>1</string>
\t\t</dict>
\t</array>
\t<key>d</key>
\t<false/>
\t<key>e</key>
\t<integer>-7</integer>
</dict>
</plist>
";
        assert_eq!(xml, expected);
    }
}
