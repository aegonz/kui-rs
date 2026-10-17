# Draft: `Buffer::set_text` panics on mixed-direction bidi paragraphs in one line

Target: cosmic-text (seen on 0.19.0). Status: draft for the owner to file.

## Summary

`Buffer::set_text` splits lines only at `\r` and `\n`. unicode-bidi ends a
paragraph at every bidi class-B character, which also includes U+001C,
U+001D, U+001E, U+0085 and U+2029. When one line holds two paragraphs of
different directions, `ShapeLine::build` fails its
`assert_eq!(line_rtl, rtl)` (`src/shape.rs`, documented under "Panics").

## Reproduction

```rust
use cosmic_text::{Attrs, Buffer, FontSystem, Metrics, Shaping};

fn main() {
    let mut font_system = FontSystem::new();
    let mut buffer = Buffer::new(&mut font_system, Metrics::new(14.0, 20.0));
    // "a", PARAGRAPH SEPARATOR, then Hebrew.
    buffer.set_text("a\u{2029}\u{05E9}\u{05DC}\u{05D5}\u{05DD}", &Attrs::new(), Shaping::Advanced, None);
    buffer.shape_until_scroll(&mut font_system, false); // panics
}
```

Other inputs that panic: `"<Hebrew>\u{2029}a"`, `"x\u{0085}<Arabic>"`,
`"\u{001C}<Hebrew>"`, `"<Hebrew>\u{2029}123"`.

## Expected

No panic. Either `set_text` splits lines at every class-B character (as
`set_rich_text` already does through `BidiParagraphs`), or `ShapeLine`
handles several paragraphs of different directions in one line.

## Workaround in our code

We map those five characters to `\n` (or to a space for single-line text)
before calling `set_text`.
