use crate::MAX_FRAME_BYTES;
use crate::protocol::{ErrorCode, ProtocolError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::{BufRead, Write};

/// Reads a single UTF-8 JSON line enforcing `MAX_FRAME_BYTES` without unbounded allocation.
/// Returns `Ok(None)` on EOF.
pub fn read_json_line<R: BufRead, T: DeserializeOwned>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<T>, ProtocolError> {
    let cap = max_bytes.clamp(1, MAX_FRAME_BYTES);
    let mut buf = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .map_err(|e| ProtocolError::new(ErrorCode::Failed, format!("读取协议帧失败：{e}")))?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len().saturating_add(pos) > cap {
                return Err(ProtocolError::new(
                    ErrorCode::BudgetExceeded,
                    format!("协议帧超出上限 {cap} 字节"),
                ));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            break;
        }
        let len = available.len();
        if buf.len().saturating_add(len) > cap {
            return Err(ProtocolError::new(
                ErrorCode::BudgetExceeded,
                format!("协议帧超出上限 {cap} 字节"),
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if buf.is_empty() {
        return Err(ProtocolError::new(ErrorCode::InvalidInput, "收到空协议帧"));
    }
    let val = serde_json::from_slice(&buf)
        .map_err(|e| ProtocolError::new(ErrorCode::InvalidInput, format!("JSON 解析失败：{e}")))?;
    Ok(Some(val))
}

/// Serializes `value` as a single JSON line and flushes immediately.
pub fn write_json_line<W: Write, T: Serialize>(
    writer: &mut W,
    value: &T,
    max_bytes: usize,
) -> Result<(), ProtocolError> {
    let cap = max_bytes.clamp(1, MAX_FRAME_BYTES);
    let encoded = serde_json::to_vec(value)
        .map_err(|e| ProtocolError::new(ErrorCode::Failed, format!("JSON 序列化失败：{e}")))?;
    if encoded.len() > cap {
        return Err(ProtocolError::new(
            ErrorCode::BudgetExceeded,
            format!("输出协议帧 {} 字节超出上限 {cap}", encoded.len()),
        ));
    }
    writer
        .write_all(&encoded)
        .and_then(|_| writer.write_all(b"\n"))
        .and_then(|_| writer.flush())
        .map_err(|e| ProtocolError::new(ErrorCode::Failed, format!("写入协议帧失败：{e}")))
}
