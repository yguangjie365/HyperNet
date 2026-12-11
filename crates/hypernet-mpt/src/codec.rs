//! E3 原型：帧编解码（serde_json 快速验证版）。
//!
//! 原型阶段用 JSON 换取可读性与调试便利；验证跑通后再换二进制格式，
//! trait 接口保持不变。超限帧拒绝，避免畸形输入打爆内存。

use anyhow::{bail, Context, Result};

use crate::frame::MptFrame;
use crate::traits::FrameCodec;

/// 原型最大帧长度（字节）。超过直接拒绝。
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// JSON 帧编解码器。
#[derive(Debug, Default, Clone, Copy)]
pub struct JsonFrameCodec;

impl FrameCodec for JsonFrameCodec {
    fn encode(&self, frame: &MptFrame) -> Result<Vec<u8>> {
        let bytes = serde_json::to_vec(frame).context("编码 MptFrame 失败")?;
        if bytes.len() > MAX_FRAME_BYTES {
            bail!("帧过大: {} > {MAX_FRAME_BYTES}", bytes.len());
        }
        Ok(bytes)
    }

    fn decode(&self, bytes: &[u8]) -> Result<MptFrame> {
        if bytes.len() > MAX_FRAME_BYTES {
            bail!("帧过大: {} > {MAX_FRAME_BYTES}", bytes.len());
        }
        serde_json::from_slice(bytes).context("解码 MptFrame 失败")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{AckPayload, DataPayload, FrameHeader, FrameKind};

    fn codec() -> JsonFrameCodec { JsonFrameCodec }

    #[test]
    fn data_frame_roundtrip() {
        let f = MptFrame::Data {
            header: FrameHeader { session: 7, path: 1, kind: FrameKind::StreamData },
            payload: DataPayload { stream: 3, seq: 42, fin: true, data: vec![1, 2, 3, 0, 255] },
        };
        let bytes = codec().encode(&f).unwrap();
        assert_eq!(codec().decode(&bytes).unwrap(), f);
    }

    #[test]
    fn all_control_frames_roundtrip() {
        let frames = vec![
            MptFrame::Ack {
                header: FrameHeader { session: 1, path: 0, kind: FrameKind::Ack },
                payload: AckPayload { stream: 2, highest_acked: 99 },
            },
            MptFrame::PathNew {
                header: FrameHeader { session: 1, path: 2, kind: FrameKind::PathNew },
                hint: "192.168.1.2:55000".into(),
            },
            MptFrame::PathStatus {
                header: FrameHeader { session: 1, path: 2, kind: FrameKind::PathStatus },
                available: true, backup: false,
            },
            MptFrame::PathAbandon {
                header: FrameHeader { session: 1, path: 2, kind: FrameKind::PathAbandon },
                code: 0,
            },
            MptFrame::Ping {
                header: FrameHeader { session: 1, path: 0, kind: FrameKind::Ping },
                sent_ms: 1234,
            },
        ];
        for f in frames {
            let bytes = codec().encode(&f).unwrap();
            assert_eq!(codec().decode(&bytes).unwrap(), f);
        }
    }

    #[test]
    fn oversized_frame_is_rejected() {
        let f = MptFrame::Data {
            header: FrameHeader { session: 1, path: 0, kind: FrameKind::StreamData },
            payload: DataPayload { stream: 1, seq: 0, fin: false, data: vec![0u8; MAX_FRAME_BYTES] },
        };
        assert!(codec().encode(&f).is_err(), "超长帧必须拒绝");
        assert!(codec().decode(&vec![0u8; MAX_FRAME_BYTES + 1]).is_err());
    }

    #[test]
    fn malformed_bytes_are_rejected() {
        assert!(codec().decode(b"not json").is_err());
    }
}
