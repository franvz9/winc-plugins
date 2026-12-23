//! Content-Length framing and base64.

use serde_json::Value;
use std::io::{self, BufRead, Read, Write};

/// Largest accepted frame body.
pub const MAX_FRAME: usize = 100 << 20;

/// Reads one frame. Returns `None` at the end of the stream or on a malformed frame.
pub fn read(input: impl BufRead) -> Option<Value> {
    read_limited(input, MAX_FRAME)
}

/// Reads one frame whose body is at most `max` bytes.
pub fn read_limited(mut input: impl BufRead, max: usize) -> Option<Value> {
    let mut length = None;
    let mut remaining = 8192;
    loop {
        let mut line = String::new();
        let count = input.by_ref().take(remaining).read_line(&mut line).ok()?;
        if count == 0 || !line.ends_with('\n') {
            return None;
        }
        remaining -= count as u64;
        if line.trim().is_empty() {
            break;
        }
        let (name, value) = line.trim().split_once(':')?;
        if name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() {
                return None;
            }
            length = Some(value.trim().parse::<usize>().ok()?);
        }
    }
    let length = length.filter(|n| *n <= max)?;
    let mut body = vec![0; length];
    input.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// Writes one frame and flushes.
pub fn write(mut out: impl Write, value: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(value)?;
    write!(out, "Content-Length: {}\r\n\r\n", body.len())?;
    out.write_all(&body)?;
    out.flush()
}

const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Standard padded base64.
pub fn encode(data: &[u8]) -> String {
    let mut result = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let mut bits = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            bits |= u32::from(*b) << (16 - 8 * i);
        }
        for i in 0..4 {
            result.push(if i <= chunk.len() {
                TABLE[((bits >> (18 - 6 * i)) & 63) as usize] as char
            } else {
                '='
            });
        }
    }
    result
}

/// Strict base64 decoding. Rejects bad padding and non-canonical trailing bits.
pub fn decode(text: &str) -> Option<Vec<u8>> {
    let mut table = [255u8; 256];
    for (i, c) in TABLE.iter().enumerate() {
        table[*c as usize] = i as u8;
    }
    let mut data = Vec::with_capacity(text.len() / 4 * 3);
    if !text.len().is_multiple_of(4) {
        return None;
    }
    for (i, chunk) in text.as_bytes().chunks(4).enumerate() {
        let mut bits = 0u32;
        let mut padding = 0;
        for b in chunk {
            bits <<= 6;
            if *b == b'=' {
                padding += 1;
                if (i + 1) * 4 != text.len() || padding > 2 {
                    return None;
                }
            } else {
                let val = table[*b as usize];
                if val == 255 || padding != 0 {
                    return None;
                }
                bits |= u32::from(val);
            }
        }
        if (padding == 1 && bits & 255 != 0) || (padding == 2 && bits & 65535 != 0) {
            return None;
        }
        data.extend_from_slice(&bits.to_be_bytes()[1..4 - padding]);
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn frames_round_trip_and_reject_oversized_bodies() {
        let mut bytes = Vec::new();
        write(&mut bytes, &json!({"a":[1,2]})).unwrap();
        assert_eq!(read(&bytes[..]), Some(json!({"a":[1,2]})));
        assert_eq!(read_limited(&bytes[..], 3), None);
        assert_eq!(
            read(&b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}"[..]),
            None
        );
    }

    #[test]
    fn base64_matches_the_standard_and_rejects_noncanonical_text() {
        for (raw, text) in [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
        ] {
            assert_eq!(encode(raw), text);
            assert_eq!(decode(text).as_deref(), Some(raw));
        }
        for bad in ["Zh==", "Zm9", "Zg=a", "=Zg=", "Zm9v!A=="] {
            assert_eq!(decode(bad), None);
        }
    }
}
