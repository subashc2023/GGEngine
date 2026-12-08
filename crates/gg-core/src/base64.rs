//! Base64 as RFC 4648 has it: the standard alphabet, padded.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// `bytes` as padded base64.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    encode_into(&mut text, bytes);
    text
}

/// Appends `bytes` to `text` as padded base64.
pub fn encode_into(text: &mut String, bytes: &[u8]) {
    for chunk in bytes.chunks(3) {
        let byte = |at: usize| chunk.get(at).copied().unwrap_or(0);
        let bits = u32::from_be_bytes([0, byte(0), byte(1), byte(2)]);
        for at in 0..4 {
            text.push(if at <= chunk.len() {
                char::from(ALPHABET[(bits >> (18 - 6 * at) & 63) as usize])
            } else {
                '='
            });
        }
    }
}

/// Decodes padded base64.
///
/// Returns `None` for a character outside the alphabet, whitespace included, or for padding
/// missing or misplaced.
#[must_use]
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let quads = text.as_chunks::<4>().0;
    let mut bytes = Vec::with_capacity(quads.len() * 3);
    for (i, quad) in quads.iter().enumerate() {
        let padding = quad.iter().rev().take_while(|&&c| c == b'=').count();
        if padding > 2 || (padding > 0 && i + 1 < quads.len()) {
            return None;
        }
        let mut bits = 0;
        for &c in &quad[..4 - padding] {
            let sextet = match c {
                b'A'..=b'Z' => c - b'A',
                b'a'..=b'z' => c - b'a' + 26,
                b'0'..=b'9' => c - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            bits = bits << 6 | u32::from(sextet);
        }
        let [_, decoded @ ..] = (bits << (6 * padding)).to_be_bytes();
        bytes.extend_from_slice(&decoded[..3 - padding]);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RFC 4648's test vectors, section 10.
    const VECTORS: [(&str, &str); 7] = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ];

    #[test]
    fn the_rfcs_vectors_encode_and_decode() {
        for (bytes, text) in VECTORS {
            assert_eq!(encode(bytes.as_bytes()), text, "{bytes}");
            assert_eq!(decode(text).as_deref(), Some(bytes.as_bytes()), "{text}");
        }
        let mut text = "Zg==".to_owned();
        encode_into(&mut text, b"fo");
        assert_eq!(text, "Zg==Zm8=", "appended");
    }

    #[test]
    fn every_byte_comes_back() {
        let every_byte: Vec<u8> = (0..=255).collect();
        for length in [254, 255, 256] {
            let bytes = &every_byte[..length];
            assert_eq!(decode(&encode(bytes)).as_deref(), Some(bytes), "{length}");
        }
    }

    /// Characters outside the alphabet (URL-safe base64's, say), and padding missing or misplaced.
    #[test]
    fn text_that_isnt_padded_base64_is_refused() {
        for text in [
            "Zm9v!A==",
            "Zm9v YmFy",
            "Zm9v-_==",
            "Zg",
            "Zg=",
            "Z===",
            "Zg==Zg==",
            "Zm=v",
        ] {
            assert_eq!(decode(text), None, "{text}");
        }
    }
}
