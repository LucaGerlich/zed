use std::ops::Range;

/// The byte range of the token at a 1-based character `position` in `statement_text`, where
/// the server reported the error. A token is a run of word characters; any other character
/// is a token of its own. None when the position lies outside the text.
pub fn error_range(statement_text: &str, position: u32) -> Option<Range<usize>> {
    let index = usize::try_from(position.checked_sub(1)?).ok()?;
    let mut characters = statement_text.char_indices().skip(index);
    let (start, first) = characters.next()?;
    if !is_word_character(first) {
        return Some(start..start + first.len_utf8());
    }
    let end = characters
        .find(|(_, character)| !is_word_character(*character))
        .map_or(statement_text.len(), |(offset, _)| offset);
    Some(start..end)
}

fn is_word_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_' || character == '$'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_the_word_at_the_position() {
        let text = "SELECT nope FROM users";
        assert_eq!(error_range(text, 8), Some(7..11));
        assert_eq!(
            &text[error_range(text, 8).expect("position is in range")],
            "nope"
        );
    }

    #[test]
    fn position_one_selects_the_first_token() {
        assert_eq!(error_range("SELECT 1", 1), Some(0..6));
    }

    #[test]
    fn position_on_the_last_character_selects_it() {
        assert_eq!(error_range("SELECT 1", 8), Some(7..8));
    }

    #[test]
    fn position_past_the_end_is_none() {
        assert_eq!(error_range("SELECT", 7), None);
        assert_eq!(error_range("", 1), None);
    }

    #[test]
    fn position_zero_is_none() {
        assert_eq!(error_range("SELECT 1", 0), None);
    }

    #[test]
    fn punctuation_and_whitespace_are_single_character_tokens() {
        let text = "SELECT a,b";
        assert_eq!(error_range(text, 9), Some(8..9));
        assert_eq!(error_range(text, 7), Some(6..7));
    }

    #[test]
    fn positions_count_characters_not_bytes() {
        // The two-byte character makes byte offsets differ from character positions here.
        let text = "SELECT 'ü' nope";
        let range = error_range(text, 12).expect("position is in range");
        assert_eq!(&text[range], "nope");
    }

    #[test]
    fn multi_byte_word_is_one_token() {
        let text = "SELECT 'ü' nope";
        let range = error_range(text, 9).expect("position is in range");
        assert_eq!(&text[range], "ü");
    }
}
