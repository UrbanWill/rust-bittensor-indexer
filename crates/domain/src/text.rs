//! Text from chain byte strings.

/// Turns a chain byte string, such as an identity's `name`, into text.
///
/// The chain types the field as bytes, not as text, so it may hold any bytes. Invalid UTF-8 becomes U+FFFD, every NUL is removed, and both ends lose what
/// `str::trim` removes, the Unicode `White_Space` set. An empty result is `None`, because a
/// field of no text and a missing field mean the same.
pub fn chain_text(bytes: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|&c| c != '\0')
        .collect();
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_trims_unicode_white_space() {
        assert_eq!(
            chain_text("\u{00A0}\u{3000}name\u{2028}\r\n\t".as_bytes()).as_deref(),
            Some("name")
        );
        assert_eq!(
            chain_text("\u{0085}name\u{0085}".as_bytes()).as_deref(),
            Some("name")
        );
        assert_eq!(
            chain_text("  🦀 rust  ".as_bytes()).as_deref(),
            Some("🦀 rust")
        );
    }

    #[test]
    fn text_keeps_format_characters_that_are_not_white_space() {
        assert_eq!(
            chain_text("\u{FEFF}name\u{FEFF}".as_bytes()).as_deref(),
            Some("\u{FEFF}name\u{FEFF}")
        );
        assert_eq!(
            chain_text("\u{200B}name\u{200B}".as_bytes()).as_deref(),
            Some("\u{200B}name\u{200B}")
        );
        assert_eq!(
            chain_text("\u{180E}name".as_bytes()).as_deref(),
            Some("\u{180E}name")
        );
    }

    #[test]
    fn text_removes_every_nul() {
        assert_eq!(chain_text(b"\0\0name\0\0").as_deref(), Some("name"));
        assert_eq!(chain_text(b"ab\0cd").as_deref(), Some("abcd"));
        assert_eq!(chain_text(b" \0 a \0").as_deref(), Some("a"));
    }

    #[test]
    fn text_is_none_when_empty() {
        assert_eq!(chain_text(b""), None);
        assert_eq!(chain_text(&[0, 0, 0]), None);
        assert_eq!(chain_text(b" \t\0\r\n "), None);
    }

    #[test]
    fn text_replaces_invalid_utf8() {
        assert_eq!(
            chain_text(&[b'a', 0xFF, b'b']).as_deref(),
            Some("a\u{FFFD}b")
        );
        assert_eq!(
            chain_text(&[b'a', 0xE2, 0x82, b'b']).as_deref(),
            Some("a\u{FFFD}b")
        );
        assert_eq!(
            chain_text(&[0x80, 0x80]).as_deref(),
            Some("\u{FFFD}\u{FFFD}")
        );
    }
}
