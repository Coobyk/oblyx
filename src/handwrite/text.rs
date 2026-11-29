//! Unicode text helpers shared by the capture pipeline.
//!
//! [`compose_latin_nfc`] is deliberately small rather than a general Unicode
//! normalization implementation: it composes the base-plus-combining-mark
//! pairs that have single-codepoint forms in cp1252. Other combining sequences
//! are preserved unchanged instead of being reordered or dropped.

const LATIN_COMPOSE: &[(char, char, char)] = &[
    ('A', '\u{300}', 'À'),
    ('A', '\u{301}', 'Á'),
    ('A', '\u{302}', 'Â'),
    ('A', '\u{303}', 'Ã'),
    ('A', '\u{308}', 'Ä'),
    ('A', '\u{30a}', 'Å'),
    ('C', '\u{327}', 'Ç'),
    ('E', '\u{300}', 'È'),
    ('E', '\u{301}', 'É'),
    ('E', '\u{302}', 'Ê'),
    ('E', '\u{308}', 'Ë'),
    ('I', '\u{300}', 'Ì'),
    ('I', '\u{301}', 'Í'),
    ('I', '\u{302}', 'Î'),
    ('I', '\u{308}', 'Ï'),
    ('N', '\u{303}', 'Ñ'),
    ('O', '\u{300}', 'Ò'),
    ('O', '\u{301}', 'Ó'),
    ('O', '\u{302}', 'Ô'),
    ('O', '\u{303}', 'Õ'),
    ('O', '\u{308}', 'Ö'),
    ('S', '\u{30c}', 'Š'),
    ('U', '\u{300}', 'Ù'),
    ('U', '\u{301}', 'Ú'),
    ('U', '\u{302}', 'Û'),
    ('U', '\u{308}', 'Ü'),
    ('Y', '\u{301}', 'Ý'),
    ('Y', '\u{308}', 'Ÿ'),
    ('Z', '\u{30c}', 'Ž'),
    ('a', '\u{300}', 'à'),
    ('a', '\u{301}', 'á'),
    ('a', '\u{302}', 'â'),
    ('a', '\u{303}', 'ã'),
    ('a', '\u{308}', 'ä'),
    ('a', '\u{30a}', 'å'),
    ('c', '\u{327}', 'ç'),
    ('e', '\u{300}', 'è'),
    ('e', '\u{301}', 'é'),
    ('e', '\u{302}', 'ê'),
    ('e', '\u{308}', 'ë'),
    ('i', '\u{300}', 'ì'),
    ('i', '\u{301}', 'í'),
    ('i', '\u{302}', 'î'),
    ('i', '\u{308}', 'ï'),
    ('n', '\u{303}', 'ñ'),
    ('o', '\u{300}', 'ò'),
    ('o', '\u{301}', 'ó'),
    ('o', '\u{302}', 'ô'),
    ('o', '\u{303}', 'õ'),
    ('o', '\u{308}', 'ö'),
    ('s', '\u{30c}', 'š'),
    ('u', '\u{300}', 'ù'),
    ('u', '\u{301}', 'ú'),
    ('u', '\u{302}', 'û'),
    ('u', '\u{308}', 'ü'),
    ('y', '\u{301}', 'ý'),
    ('y', '\u{308}', 'ÿ'),
    ('z', '\u{30c}', 'ž'),
];

fn compose_latin_pair(base: char, mark: char) -> Option<char> {
    LATIN_COMPOSE
        .iter()
        .find(|&&(b, m, _)| b == base && m == mark)
        .map(|&(_, _, composed)| composed)
}

/// Compose the common Latin NFD pairs used by Western European text.
///
/// This is not full NFC: combining-class ordering and characters outside the
/// table are intentionally left untouched. In particular, an unsupported
/// combining mark remains its own Unicode scalar value and will be segmented,
/// harvested, or reported missing like any other unsupported character.
pub(crate) fn compose_latin_nfc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = None;
    for ch in text.chars() {
        if let Some(base) = last
            && let Some(composed) = compose_latin_pair(base, ch)
        {
            out.pop();
            out.push(composed);
            last = Some(composed);
        } else {
            out.push(ch);
            last = Some(ch);
        }
    }
    out
}

pub(crate) fn is_lowercase_word(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_lowercase() && c.is_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latin_combining_pairs_compose_without_touching_other_text() {
        assert_eq!(compose_latin_nfc("u\u{308}"), "ü");
        assert_eq!(compose_latin_nfc("c\u{327}oeur"), "çoeur");
        assert_eq!(compose_latin_nfc("e\u{301}le\u{300}ve"), "élève");
        assert_eq!(compose_latin_nfc("q\u{308}"), "q\u{308}");
    }

    #[test]
    fn lowercase_words_are_unicode_aware() {
        assert!(is_lowercase_word("schöne"));
        assert!(is_lowercase_word("élève"));
        assert!(is_lowercase_word("cœur"));
        assert!(!is_lowercase_word("Grüße"));
        assert!(!is_lowercase_word("café!"));
    }
}
