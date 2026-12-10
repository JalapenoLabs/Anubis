//! A text with its escapes decoded, and where each decoded byte came from.
//!
//! Redaction reads a decoded copy of a text to find the secrets its escapes
//! hid, then masks the text as written: [`Decoded::origin`] maps a span of the
//! copy back to the bytes it was decoded from, and [`Decoded::escaped`] says
//! whether an escape produced any of it. The copy itself is never written out,
//! so what it decodes to (a control character, a stray quote) never reaches a
//! report.

use std::ops::Range;

/// How many times a text is decoded, for an escape escaped again (`%252D`).
///
/// Three covers a value encoded once by its writer, once by a URL it rode in,
/// and once by a log line that quoted the URL. Past that, nothing honest nests.
const MAX_DECODE_ROUNDS: usize = 3;

/// A text with every escape in it decoded, escapes nested in escapes included.
///
/// Decodes `%XX` (consecutive ones together, as UTF-8 bytes, a sequence that
/// is not UTF-8 read as U+FFFD), `\uXXXX` (surrogate pairs joined, a lone one
/// read as U+FFFD), `\xXX`, `\/`, and `\"`, and leaves everything else as it
/// is.
#[derive(Debug)]
pub(super) struct Decoded {
    /// The decoded copy.
    pub(super) text: String,
    /// For each byte of `text`, the span of the original it came from.
    origins: Vec<Range<usize>>,
    /// For each byte of `text`, whether an escape produced it.
    from_escape: Vec<bool>,
}

impl Decoded {
    /// Decodes `text`, round after round, until a round changes nothing or
    /// [`MAX_DECODE_ROUNDS`] have run.
    pub(super) fn of(text: &str) -> Self {
        let mut decoded = Self {
            text: text.to_owned(),
            origins: text
                .char_indices()
                .flat_map(|(at, character)| {
                    std::iter::repeat_n(at..at + character.len_utf8(), character.len_utf8())
                })
                .collect(),
            from_escape: vec![false; text.len()],
        };
        for _round in 0..MAX_DECODE_ROUNDS {
            let next = decode_once(&decoded.text);
            if next.text == decoded.text {
                break;
            }
            decoded = decoded.through(next);
        }
        decoded
    }

    /// The span of the original that `range` of the decoded copy came from.
    pub(super) fn origin(&self, range: Range<usize>) -> Range<usize> {
        let first = &self.origins[range.start];
        let last = &self.origins[range.end - 1];
        first.start..last.end
    }

    /// Whether an escape produced any byte of `range` of the decoded copy.
    pub(super) fn escaped(&self, range: Range<usize>) -> bool {
        self.from_escape[range].iter().any(|&escaped| escaped)
    }

    /// Each byte of `range` of the decoded copy: the span of the original it
    /// came from, and whether an escape produced it.
    pub(super) fn bytes(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, bool)> + '_ {
        self.origins[range.clone()]
            .iter()
            .cloned()
            .zip(self.from_escape[range].iter().copied())
    }

    /// `next`, a round decoded from this one, with its origins traced back to
    /// the original text.
    fn through(self, next: Self) -> Self {
        let origins = next
            .origins
            .iter()
            .map(|within| self.origins[within.start].start..self.origins[within.end - 1].end)
            .collect();
        let from_escape = next
            .origins
            .iter()
            .zip(&next.from_escape)
            .map(|(within, &escaped)| escaped || self.from_escape[within.clone()].contains(&true))
            .collect();

        Self {
            text: next.text,
            origins,
            from_escape,
        }
    }

    /// Appends `character`, decoded from `origin` of the text being decoded.
    fn push(&mut self, character: char, origin: Range<usize>, escaped: bool) {
        let length = character.len_utf8();
        self.text.push(character);
        self.origins.extend(std::iter::repeat_n(origin, length));
        self.from_escape
            .extend(std::iter::repeat_n(escaped, length));
    }
}

/// One round of decoding `text`, each decoded byte's origin a span of `text`.
fn decode_once(text: &str) -> Decoded {
    let bytes = text.as_bytes();
    let mut decoded = Decoded {
        text: String::with_capacity(text.len()),
        origins: Vec::with_capacity(text.len()),
        from_escape: Vec::with_capacity(text.len()),
    };
    let mut index = 0;

    while index < bytes.len() {
        let rest = &bytes[index..];

        if let [b'%', high, low, ..] = rest
            && hex_byte(*high, *low).is_some()
        {
            // Consecutive percent escapes are one byte sequence, which a
            // character of more than one byte is spelled as.
            let mut sequence = Vec::new();
            let mut spans = Vec::new();
            while let [b'%', high, low, ..] = &bytes[index..]
                && let Some(byte) = hex_byte(*high, *low)
            {
                sequence.push(byte);
                spans.push(index..index + 3);
                index += 3;
            }
            let mut at = 0;
            for chunk in sequence.utf8_chunks() {
                for character in chunk.valid().chars() {
                    let length = character.len_utf8();
                    let origin = spans[at].start..spans[at + length - 1].end;
                    decoded.push(character, origin, true);
                    at += length;
                }
                if !chunk.invalid().is_empty() {
                    let length = chunk.invalid().len();
                    let origin = spans[at].start..spans[at + length - 1].end;
                    decoded.push(char::REPLACEMENT_CHARACTER, origin, true);
                    at += length;
                }
            }
            continue;
        }

        if let [b'\\', b'u', ..] = rest
            && let Some(unit) = hex_unit(&rest[2..])
        {
            // A high surrogate joins the low one after it into one character.
            let low_unit = (0xD800..0xDC00).contains(&unit).then(|| {
                rest.get(6..8)
                    .filter(|escape| *escape == b"\\u")
                    .and_then(|_| hex_unit(&rest[8..]))
                    .filter(|low| (0xDC00..0xE000).contains(low))
            });
            let (character, consumed) = match low_unit.flatten() {
                Some(low) => (char::decode_utf16([unit, low]).next(), 12),
                None => (char::decode_utf16([unit]).next(), 6),
            };
            let character = character
                .and_then(Result::ok)
                .unwrap_or(char::REPLACEMENT_CHARACTER);
            decoded.push(character, index..index + consumed, true);
            index += consumed;
            continue;
        }

        if let [b'\\', b'x', high, low, ..] = rest
            && let Some(byte) = hex_byte(*high, *low)
        {
            decoded.push(char::from(byte), index..index + 4, true);
            index += 4;
            continue;
        }

        if let [b'\\', escaped @ (b'/' | b'"'), ..] = rest {
            decoded.push(char::from(*escaped), index..index + 2, true);
            index += 2;
            continue;
        }

        let character = text[index..]
            .chars()
            .next()
            .expect("an index inside the text starts a character");
        let length = character.len_utf8();
        decoded.push(character, index..index + length, false);
        index += length;
    }

    decoded
}

/// The byte two hex digits spell, or `None` when either is not one.
fn hex_byte(high: u8, low: u8) -> Option<u8> {
    let high = char::from(high).to_digit(16)?;
    let low = char::from(low).to_digit(16)?;
    u8::try_from(high * 16 + low).ok()
}

/// The UTF-16 unit the first four bytes of `digits` spell as hex.
fn hex_unit(digits: &[u8]) -> Option<u16> {
    let digits = std::str::from_utf8(digits.get(..4)?).ok()?;
    u16::from_str_radix(digits, 16).ok()
}

#[cfg(test)]
mod tests {
    use super::Decoded;

    fn decode(text: &str) -> String {
        Decoded::of(text).text
    }

    #[test]
    fn every_escape_is_read_and_the_rest_left() {
        assert_eq!(decode("a%2Db"), "a-b");
        assert_eq!(decode(r"a-b"), "a-b");
        assert_eq!(
            decode(r"😀"),
            "\u{1F600}",
            "a surrogate pair is one character"
        );
        assert_eq!(
            decode(r"\ud83dx"),
            "\u{FFFD}x",
            "a lone surrogate is a replacement"
        );
        assert_eq!(decode(r"a\x2db\/c"), "a-b/c");
        assert_eq!(decode(r#"a\"b"#), r#"a"b"#);
        assert_eq!(decode("%25252D"), "-", "three rounds");
        assert_eq!(decode("95% full %zz"), "95% full %zz");
        assert_eq!(
            decode("caf%C3%A9"),
            "café",
            "consecutive escapes are one sequence"
        );
        assert_eq!(decode("%FF"), "\u{FFFD}", "bytes that are not UTF-8");
    }

    #[test]
    fn every_decoded_byte_knows_where_it_came_from() {
        let decoded = Decoded::of("ab%2Dc\\u00e9d");
        assert_eq!(decoded.text, "ab-céd");
        // `-` came from `%2D`, the three bytes at 2.
        assert_eq!(decoded.origin(2..3), 2..5);
        assert!(decoded.escaped(2..3));
        assert!(!decoded.escaped(0..2));
        // `é`, two bytes decoded, came from the six of `é`.
        assert_eq!(decoded.origin(4..6), 6..12);
        assert_eq!(decoded.origin(0..7), 0..13);
    }

    #[test]
    fn an_escape_escaped_again_traces_back_to_the_text_as_written() {
        let decoded = Decoded::of("x%252Dy");
        assert_eq!(decoded.text, "x-y");
        assert_eq!(decoded.origin(1..2), 1..6);
        assert!(decoded.escaped(1..2));
    }
}
