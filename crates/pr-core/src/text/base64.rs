//! Rust-only, no C# counterpart: base64 with the standard alphabet and padding (RFC 4648, section 4), on one line.

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    // Only a hint: a length that does not fit is left to the string to grow.
    let capacity = bytes.len().div_ceil(3).checked_mul(4).unwrap_or(0);
    let mut text = String::with_capacity(capacity);
    for chunk in bytes.chunks(3) {
        let mut group = [0u8; 4];
        for (to, from) in group.iter_mut().skip(1).zip(chunk) {
            *to = *from;
        }
        let bits = u32::from_be_bytes(group);
        // A chunk of n bytes fills n + 1 characters; the rest is padding.
        for (index, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            let sextet = (bits >> shift) & 0x3F;
            text.push(if index <= chunk.len() {
                char::from(ALPHABET[sextet as usize])
            } else {
                '='
            });
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encode_rfc4648_vectors() {
        for (plain, expected) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(encode(plain.as_bytes()), expected, "{plain:?}");
        }
    }

    #[test]
    fn encode_extreme_bytes_of_every_remainder() {
        assert_eq!(encode(&[0]), "AA==");
        assert_eq!(encode(&[0, 0]), "AAA=");
        assert_eq!(encode(&[0, 0, 0]), "AAAA");
        assert_eq!(encode(&[255]), "/w==");
        assert_eq!(encode(&[255, 255]), "//8=");
        assert_eq!(encode(&[255, 255, 255]), "////");
        assert_eq!(encode(&[0, 255, 0, 255]), "AP8A/w==");
        assert_eq!(encode(&[0xFB, 0xEF, 0xBE]), "++++");
    }
}
