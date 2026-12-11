//! E3 原型：按序重组器的参考实现骨架。
//!
//! 目标：验证「乱序/重复到达的数据片能被幂等重组并按序交付」。
//! 第一版用 `BTreeMap<SeqNo, Vec<u8>>` + 累计确认，不做 FEC。
//! 这是原型验证用的最简单实现，性能不是目标。

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;

use crate::frame::{DataPayload, SeqNo, StreamId};
use crate::traits::Reassembler;

/// 单流的重组状态。
#[derive(Debug, Default)]
struct StreamReassembly {
    /// 已收到但尚未连续交付的数据片。
    pending: BTreeMap<SeqNo, Vec<u8>>,
    /// 期望的下一个序号（已连续交付到的位置 + 1）。
    next: SeqNo,
    /// 累计确认到的最高序号。
    acked: Option<SeqNo>,
}

/// 基于 BTreeMap 的重组器（原型实现）。
#[derive(Debug, Default)]
pub struct OrderedReassembler {
    streams: HashMap<StreamId, StreamReassembly>,
}

impl OrderedReassembler {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Reassembler for OrderedReassembler {
    fn push(&mut self, stream: StreamId, seq: SeqNo, payload: &DataPayload) -> Result<bool> {
        let s = self.streams.entry(stream).or_default();
        // 重复片：已确认或已缓存的直接忽略，保证幂等。
        if s.acked.is_some_and(|a| seq <= a) {
            return Ok(false);
        }
        if seq < s.next || s.pending.contains_key(&seq) {
            return Ok(false);
        }
        s.pending.insert(seq, payload.data.clone());
        // 连续交付：只要有 next 开始的片段就一直取。
        let mut advanced = false;
        while s.pending.remove(&s.next).is_some() {
            s.next += 1;
            advanced = true;
        }
        Ok(advanced)
    }

    fn take_ready(&mut self, _stream: StreamId) -> Option<Vec<u8>> {
        // 原型阶段：实际字节由调用方从 push 的 payload 中累积；
        // 该接口保留给后续「按序缓冲区」实现，当前返回 None 表示无额外输出。
        None
    }

    fn ack(&mut self, stream: StreamId, highest: SeqNo) -> Result<()> {
        let s = self.streams.entry(stream).or_default();
        s.acked = Some(s.acked.map_or(highest, |a| a.max(highest)));
        Ok(())
    }

    fn oldest_unacked(&self, stream: StreamId) -> Option<SeqNo> {
        let s = self.streams.get(&stream)?;
        let acked = s.acked.unwrap_or(0);
        // acked+1 是最小未确认序号；若它已到达 next（下一个待交付位置），
        // 说明所有已交付片都已确认，无需重传。
        if acked + 1 < s.next {
            Some(acked + 1)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload(seq: SeqNo) -> DataPayload {
        DataPayload { stream: 1, seq, fin: false, data: vec![seq as u8] }
    }

    #[test]
    fn out_of_order_pieces_advance_when_contiguous() {
        let mut r = OrderedReassembler::new();
        assert!(!r.push(1, 2, &payload(2)).unwrap(), "乱序片 2 不能单独交付");
        assert!(!r.push(1, 1, &payload(1)).unwrap(), "缺片 0 仍不能交付");
        assert!(r.push(1, 0, &payload(0)).unwrap(), "补齐 0/1/2 后应连续交付");
    }

    #[test]
    fn duplicate_pieces_are_idempotent() {
        let mut r = OrderedReassembler::new();
        assert!(r.push(1, 0, &payload(0)).unwrap(), "首个期望片立即交付");
        assert!(!r.push(1, 0, &payload(0)).unwrap(), "重复片不得重复推进序号");
    }

    #[test]
    fn ack_tracks_oldest_unacked() {
        let mut r = OrderedReassembler::new();
        r.push(1, 0, &payload(0)).unwrap();
        r.push(1, 1, &payload(1)).unwrap();
        assert_eq!(r.oldest_unacked(1), Some(1), "seq1 已交付但未确认");
        r.ack(1, 1).unwrap();
        assert_eq!(r.oldest_unacked(1), None, "全部交付片均已确认");
    }
}
