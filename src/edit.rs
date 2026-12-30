/// One part of a text, and what to put in its place.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub to: String,
}

impl Edit {
    pub fn new(start: usize, end: usize, to: impl Into<String>) -> Self {
        Self { start, end, to: to.into() }
    }

    pub fn apply(&self, text: &str) -> String {
        [&text[..self.start], &self.to, &text[self.end..]].concat()
    }

    /// The same for each edit that gives the same text: how much of the start stays, how much of the
    /// rest goes, and what comes there. None for one that changes nothing.
    pub fn result(&self, text: &str) -> Option<(usize, usize, Vec<u8>)> {
        let at = self.first_byte(text)?;
        let (old, length) = (text.as_bytes(), text.len() - (self.end - self.start) + self.to.len());
        let most = text.len().min(length) - at;
        // What comes after the edit is the same.
        let after = (text.len() - self.end).min(most);
        let same = (after..most).find(|back| old[text.len() - 1 - back] != self.byte(old, length - 1 - back)).unwrap_or(most);
        let added = (at..length - same).map(|index| self.byte(old, index)).collect();
        Some((at, text.len() - same - at, added))
    }

    /// The byte of the edited text at an index.
    fn byte(&self, old: &[u8], index: usize) -> u8 {
        if index < self.start {
            old[index]
        } else if let Some(byte) = self.to.as_bytes().get(index - self.start) {
            *byte
        } else {
            old[index - self.to.len() + self.end - self.start]
        }
    }

    fn first_byte(&self, text: &str) -> Option<usize> {
        let (old, length) = (text.as_bytes(), text.len() - (self.end - self.start) + self.to.len());
        let shared = (self.start..old.len().min(length)).find(|index| old[*index] != self.byte(old, *index));
        shared.or_else(|| (old.len() != length).then_some(old.len().min(length)))
    }

    /// The offset of the first character that differs, or that is added or gone.
    pub fn first_difference(&self, text: &str) -> usize {
        text.floor_char_boundary(self.first_byte(text).unwrap_or(text.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gives_the_same_result_for_edits_that_give_the_same_text() {
        let text = "aab, b, c";
        for (one, other, is_same) in [
            (Edit::new(0, 1, ""), Edit::new(1, 2, ""), true),
            (Edit::new(3, 6, ""), Edit::new(2, 5, ""), true),
            (Edit::new(0, 9, "aab, c"), Edit::new(5, 8, ""), true),
            (Edit::new(0, 1, "a"), Edit::new(4, 4, ""), true),
            (Edit::new(0, 0, "a"), Edit::new(2, 2, "a"), true),
            (Edit::new(9, 9, "!"), Edit::new(8, 9, "c!"), true),
            (Edit::new(0, 1, ""), Edit::new(2, 3, ""), false),
            (Edit::new(5, 6, "x"), Edit::new(5, 6, "y"), false),
        ] {
            assert_eq!(one.apply(text) == other.apply(text), is_same, "{one:?} {other:?}");
            assert_eq!(one.result(text) == other.result(text), is_same, "{one:?} {other:?}");
            assert_eq!(one.result(text).is_none(), one.apply(text) == text);
        }
    }

    #[test]
    fn finds_the_first_character_that_differs() {
        assert_eq!(Edit::new(0, 9, "aab, c").first_difference("aab, b, c"), 5);
        assert_eq!(Edit::new(0, 3, "振").first_difference("空り"), 0);
        assert_eq!(Edit::new(1, 1, "b").first_difference("a"), 1);
    }
}
