//! Text from chain byte strings, as the squid reads it.

/// The code points of JavaScript's `String.prototype.trim`: the ECMAScript WhiteSpace set (tab,
/// vertical tab, form feed, space, no-break space, byte order mark, and every Unicode `Zs`) and
/// the LineTerminator set. It differs from `char::is_whitespace`, which counts U+0085 and not
/// U+FEFF.
const JS_WHITESPACE: [char; 25] = [
    '\u{0009}', '\u{000A}', '\u{000B}', '\u{000C}', '\u{000D}', '\u{0020}', '\u{00A0}', '\u{1680}',
    '\u{2000}', '\u{2001}', '\u{2002}', '\u{2003}', '\u{2004}', '\u{2005}', '\u{2006}', '\u{2007}',
    '\u{2008}', '\u{2009}', '\u{200A}', '\u{2028}', '\u{2029}', '\u{202F}', '\u{205F}', '\u{3000}',
    '\u{FEFF}',
];

/// Trims the ends of `s` like JavaScript's `trim()`.
fn trim_js(s: &str) -> &str {
    s.trim_matches(|c| JS_WHITESPACE.contains(&c))
}

/// Turns a chain byte string into the string the squid serves.
///
/// Invalid UTF-8 becomes U+FFFD, every NUL is removed, and the ends are trimmed like JavaScript's
/// `trim()`. An empty result is `None`.
pub fn chain_text(bytes: &[u8]) -> Option<String> {
    let text: String = String::from_utf8_lossy(bytes)
        .chars()
        .filter(|&c| c != '\0')
        .collect();
    let trimmed = trim_js(&text);
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_trims_like_javascript() {
        assert_eq!(
            chain_text("\u{FEFF}name\u{FEFF}".as_bytes()).as_deref(),
            Some("name")
        );
        assert_eq!(
            chain_text("\u{00A0}\u{3000}name\u{2028}\r\n\t".as_bytes()).as_deref(),
            Some("name")
        );
        assert_eq!(
            chain_text("\u{0085}name\u{0085}".as_bytes()).as_deref(),
            Some("\u{0085}name\u{0085}")
        );
        assert_eq!(
            chain_text("\u{200B}name\u{200B}".as_bytes()).as_deref(),
            Some("\u{200B}name\u{200B}")
        );
        assert_eq!(
            chain_text("\u{180E}name".as_bytes()).as_deref(),
            Some("\u{180E}name")
        );
        assert_eq!(
            chain_text("  🦀 rust  ".as_bytes()).as_deref(),
            Some("🦀 rust")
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
