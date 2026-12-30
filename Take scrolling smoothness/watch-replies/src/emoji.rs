//! Emoji are not shown (they were slow): a message's emoji, and the signs that join or tint them, are left out.

/// An emoji, or a sign that belongs to one (joiner, variation selector, skin tone, keycap, tag).
pub fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x200D | 0x20E3 | 0xFE0E | 0xFE0F
        | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x2194..=0x21AA | 0x231A..=0x23FF | 0x24C2 | 0x25AA..=0x25FE
        | 0x2600..=0x27BF | 0x2934 | 0x2935 | 0x2B05..=0x2B55 | 0x3030 | 0x303D | 0x3297 | 0x3299
        | 0x1F000..=0x1FAFF | 0xE0020..=0xE007F)
}

#[cfg(test)]
mod tests {
    use super::is_emoji;

    #[test]
    fn emoji_are_left_out_and_letters_stay() {
        for c in ['😀', '👍', '❤', '\u{FE0F}', '\u{200D}', '🏽', '⭐', '✅'] { assert!(is_emoji(c), "{c}"); }
        for c in ['a', 'Z', '?', '…', '·', 'م', 'é', 'я', 'क'] { assert!(!is_emoji(c), "{c}"); }
    }
}
