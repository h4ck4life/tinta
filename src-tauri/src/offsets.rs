//! The webview addresses text in UTF-16 code units while Rust strings use bytes. Commands convert
//! at the boundary with these helpers so the rest of the backend only ever sees valid byte offsets.

/// Byte offset of a UTF-16 offset, clamped to the text and to a character boundary.
pub fn to_byte(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (byte, ch) in text.char_indices() {
        if units >= utf16 {
            return byte;
        }
        units += ch.len_utf16();
        if units > utf16 {
            return byte;
        }
    }
    text.len()
}

/// UTF-16 offset of a byte offset, clamped to the text and to a character boundary.
pub fn to_utf16(text: &str, byte: usize) -> usize {
    let mut end = byte.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_between_utf16_and_bytes_at_character_boundaries() {
        let text = "é日😀x";
        assert_eq!((0..=6).map(|i| to_byte(text, i)).collect::<Vec<_>>(), [0, 2, 5, 5, 9, 10, 10]);
        assert_eq!([0, 2, 5, 9, 10, 99].map(|b| to_utf16(text, b)), [0, 1, 2, 4, 5, 5]);
        assert_eq!(to_utf16(text, 1), 0, "inside a character clamps down");
    }
}
