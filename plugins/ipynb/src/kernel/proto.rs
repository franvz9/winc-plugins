//! Jupyter 协议的消息：签名、分帧和读取。

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::msg::Msg;
use crate::util;

pub const DELIMITER: &[u8] = b"<IDS|MSG>";
const PROTOCOL_VERSION: &str = "5.3";

/// `parts` 拼接后的 HMAC-SHA256。
pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut padded = [0u8; BLOCK];
    if key.len() > BLOCK {
        padded[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(padded.map(|b| b ^ 0x36));
    for part in parts {
        inner.update(part);
    }
    let mut outer = Sha256::new();
    outer.update(padded.map(|b| b ^ 0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// 当前时间，ISO 8601 格式的 UTC 文本。
pub fn timestamp() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() as i64;
    let (year, month, day) = civil(secs.div_euclid(86_400));
    let rest = secs.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:06}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60,
        now.subsec_micros()
    )
}

/// 构造一条消息的帧。签名覆盖四个 JSON 部分。
pub fn pack(
    key: &[u8],
    session: &str,
    msg_type: &str,
    content: &Value,
    buffers: &[Vec<u8>],
) -> (String, Vec<Vec<u8>>) {
    let msg_id = util::random_hex(32);
    let header = json!({
        "date": timestamp(),
        "msg_id": msg_id,
        "msg_type": msg_type,
        "session": session,
        "username": "username",
        "version": PROTOCOL_VERSION,
    });
    let parts: Vec<Vec<u8>> = [&header, &json!({}), &json!({}), content]
        .iter()
        .map(|v| serde_json::to_vec(v).unwrap_or_default())
        .collect();
    let signature = if key.is_empty() {
        String::new()
    } else {
        let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
        util::hex(&hmac_sha256(key, &refs))
    };
    let mut frames = vec![DELIMITER.to_vec(), signature.into_bytes()];
    frames.extend(parts);
    frames.extend(buffers.iter().cloned());
    (msg_id, frames)
}

/// 两段字节是否相同。长度相同时耗时不取决于内容。
fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// 读取一条消息的帧。签名错误或部分格式不正确的消息会被丢弃。
pub fn unpack(key: &[u8], frames: &[Vec<u8>]) -> Option<Msg> {
    let at = frames.iter().position(|f| f == DELIMITER)?;
    let rest = &frames[at + 1..];
    if rest.len() < 5 {
        return None;
    }
    if !key.is_empty() {
        let refs: Vec<&[u8]> = rest[1..5].iter().map(Vec::as_slice).collect();
        let expected = util::hex(&hmac_sha256(key, &refs));
        if !same_bytes(&rest[0], expected.as_bytes()) {
            return None;
        }
    }
    let header: Value = serde_json::from_slice(&rest[1]).ok()?;
    let parent: Value = serde_json::from_slice(&rest[2]).ok()?;
    let metadata: Value = serde_json::from_slice(&rest[3]).ok()?;
    let content: Value = serde_json::from_slice(&rest[4]).ok()?;
    Some(Msg {
        msg_type: header["msg_type"].as_str().unwrap_or_default().to_owned(),
        parent_id: parent["msg_id"].as_str().map(str::to_owned),
        content,
        metadata,
        buffers: rest[5..].to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_matches_the_published_test_vector() {
        let mac = hmac_sha256(b"Jefe", &[b"what do ya want ", b"for nothing?"]);
        assert_eq!(
            util::hex(&mac),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn packed_messages_unpack_with_the_key_only() {
        let (id, frames) = pack(
            b"secret",
            "s1",
            "comm_msg",
            &json!({"comm_id": "c"}),
            &[vec![1, 2, 3]],
        );
        let msg = unpack(b"secret", &frames).expect("a message");
        assert_eq!(msg.msg_type, "comm_msg");
        assert_eq!(id.len(), 32);
        assert_eq!(msg.content["comm_id"], "c");
        assert_eq!(msg.buffers, vec![vec![1, 2, 3]]);
        assert!(unpack(b"other", &frames).is_none());
    }
}
