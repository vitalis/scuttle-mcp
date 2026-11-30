//! The part of a long text that one `web_fetch` call returns. Positions count
//! characters (Unicode scalar values), so a window never splits a UTF-8 sequence.

pub const DEFAULT_MAX_LENGTH: usize = 20_000;
pub const MAX_LENGTH: usize = 100_000;
/// The most digits of the total that a child sends.
const MAX_TOTAL_DIGITS: usize = 20;

/// The window that a caller asked for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Span {
    pub start: usize,
    /// From 1 to `MAX_LENGTH`.
    pub max_length: usize,
}

impl Span {
    /// Whether there is no window here to return. The start of an empty text is not
    /// past its end.
    pub fn is_past_end(self, total: usize) -> bool {
        self.start > 0 && self.start >= total
    }
}

/// A window of a text, and the length of the whole text.
#[derive(Debug, PartialEq)]
pub struct Window {
    pub text: String,
    pub total: usize,
}

impl Window {
    /// Takes the window at `span` from the characters of a whole text, keeping no more
    /// of the text than that. A window that stops short of the end of the text ends
    /// just after the last newline in its last tenth, if there is one.
    pub fn of(chars: impl IntoIterator<Item = char>, span: Span) -> Self {
        let mut chars = chars.into_iter().fuse();
        let skipped = chars.by_ref().take(span.start).count();
        let mut text = String::new();
        let mut length = 0;
        for character in chars.by_ref().take(span.max_length) {
            text.push(character);
            length += 1;
        }
        let after = chars.count();
        if after > 0 {
            let newline = text
                .char_indices()
                .rev()
                .take(span.max_length / 10)
                .find(|&(_, character)| character == '\n');
            if let Some((at, _)) = newline {
                text.truncate(at + 1);
            }
        }
        Window {
            text,
            total: skipped + length + after,
        }
    }

    /// Where the next window starts, if this one, taken at `span`, is not the last.
    pub fn next_index(&self, span: Span) -> Option<usize> {
        let end = span.start.saturating_add(self.text.chars().count());
        (end < self.total).then_some(end)
    }

    /// How a parsing child sends a window: the total on a line of its own, then the
    /// text.
    pub fn encode(&self) -> Vec<u8> {
        format!("{}\n{}", self.total, self.text).into_bytes()
    }

    /// The most bytes that `encode` writes for a window at `span`.
    pub fn max_encoded_bytes(span: Span) -> usize {
        MAX_TOTAL_DIGITS + 1 + span.max_length * char::MAX.len_utf8()
    }

    /// Reads what `encode` wrote for a window at `span`. Anything else is refused:
    /// the child that wrote it was handling untrusted input.
    pub fn decode(output: &[u8], span: Span) -> Option<Self> {
        let (total, text) = std::str::from_utf8(output).ok()?.split_once('\n')?;
        // `parse` would also take a leading `+`.
        if total.len() > MAX_TOTAL_DIGITS || !total.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let total: usize = total.parse().ok()?;
        let length = text.chars().count();
        // A window holds some of the text from its start, unless there is none there.
        let there = total.saturating_sub(span.start).min(span.max_length);
        (length <= there && (length > 0) == (there > 0)).then(|| Window {
            text: text.into(),
            total,
        })
    }
}

/// The characters of `bytes` as `String::from_utf8_lossy` would read them, without
/// making a copy of them all.
pub fn lossy_chars(bytes: &[u8]) -> impl Iterator<Item = char> {
    bytes.utf8_chunks().flat_map(|chunk| {
        let replaced = (!chunk.invalid().is_empty()).then_some(char::REPLACEMENT_CHARACTER);
        chunk.valid().chars().chain(replaced)
    })
}
