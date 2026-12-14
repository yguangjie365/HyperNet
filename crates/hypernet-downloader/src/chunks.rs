//! Range 分块计划（设计 §3.4 第 3 条）。
//!
//! 目标分块数 ≈ 并发上限 × 2（为工作窃取留余量），块大小 =
//! `Content-Length / 目标分块数`，再 clamp 到 [1 MiB, 16 MiB]。
//!
//! **块不能太小**：每个块都是一次独立的 curl 进程调用，含 DNS + TCP + TLS
//! 完整握手（实测约 1s）。2 MiB 的块在 18 MB/s 下传输仅 0.13s，握手开销
//! 是传输时间的 8 倍，导致「下完一块要顿一下」。把每连接块数从 3 降到 2、
//! 上限提到 16 MiB，可用更少的握手传同样字节。
//! 本模块是纯函数：不发起网络请求，不触碰磁盘。

/// 小于 1 MiB 的文件不切块（设计 §3.4）。
pub const MIN_CHUNK_BYTES: u64 = 1024 * 1024;
/// 块大小上限，避免单块过大拖尾与内存压力。大文件用更大块换取更少握手。
pub const MAX_CHUNK_BYTES: u64 = 16 * 1024 * 1024;
/// 每连接预留的块数。2 = 每个 worker 平均两块，既有工作窃取余量
/// （慢块不会成为唯一拖尾），又不至于把块切碎到握手开销主导。
pub const CHUNKS_PER_CONNECTION: usize = 2;

/// 单个 Range 块，`start`/`end` 均为闭区间字节偏移。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub index: usize,
    pub start: u64,
    pub end: u64,
}

impl Chunk {
    pub fn len(&self) -> u64 {
        self.end - self.start + 1
    }

    pub fn is_empty(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChunkPlan {
    /// Content-Length 缺失、不支持 Range 或文件过小：安全降级单流。
    SingleStream { total: Option<u64> },
    /// Range 分块方案。
    Ranged {
        total: u64,
        chunk_size: u64,
        chunks: Vec<Chunk>,
    },
}

impl ChunkPlan {
    pub fn chunk_count(&self) -> usize {
        match self {
            Self::SingleStream { .. } => 1,
            Self::Ranged { chunks, .. } => chunks.len(),
        }
    }
}

fn divide_ceil(value: u64, divisor: u64) -> u64 {
    value / divisor + u64::from(value % divisor != 0)
}

/// 分块参数（供环境变量实验覆盖；默认值即设计值）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkTuning {
    pub chunks_per_connection: usize,
    pub max_chunk_bytes: u64,
}

impl Default for ChunkTuning {
    fn default() -> Self {
        Self {
            chunks_per_connection: CHUNKS_PER_CONNECTION,
            max_chunk_bytes: MAX_CHUNK_BYTES,
        }
    }
}

impl ChunkTuning {
    /// 读取实验覆盖：`HYPERNET_DL_CHUNKS_PER_CONNECTION`（1..=8）、
    /// `HYPERNET_DL_MAX_CHUNK_MB`（1..=256）。默认值保持不变。
    pub fn from_env() -> Self {
        let per = std::env::var("HYPERNET_DL_CHUNKS_PER_CONNECTION")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(CHUNKS_PER_CONNECTION)
            .clamp(1, 8);
        let max_mb = std::env::var("HYPERNET_DL_MAX_CHUNK_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(MAX_CHUNK_BYTES / (1024 * 1024))
            .clamp(1, 256);
        Self {
            chunks_per_connection: per,
            max_chunk_bytes: max_mb * 1024 * 1024,
        }
    }

    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// 生成分块计划。
///
/// 降级条件（v1.5 稳健性兜底）：无 Content-Length、服务器不支持 Range、
/// 文件小于 1 MiB、并发上限为 0——任一命中即返回 `SingleStream`。
pub fn plan_chunks(
    total_bytes: Option<u64>,
    supports_range: bool,
    concurrency_cap: usize,
) -> ChunkPlan {
    plan_chunks_tuned(
        total_bytes,
        supports_range,
        concurrency_cap,
        ChunkTuning::default(),
    )
}

/// 与 [`plan_chunks`] 相同，但允许实验覆盖分块参数。
pub fn plan_chunks_tuned(
    total_bytes: Option<u64>,
    supports_range: bool,
    concurrency_cap: usize,
    tuning: ChunkTuning,
) -> ChunkPlan {
    let Some(total) = total_bytes else {
        return ChunkPlan::SingleStream { total: None };
    };
    if total == 0 || !supports_range || total < MIN_CHUNK_BYTES || concurrency_cap == 0 {
        return ChunkPlan::SingleStream { total: Some(total) };
    }

    let target_count = concurrency_cap.saturating_mul(tuning.chunks_per_connection) as u64;
    let raw = total / target_count;
    let chunk_size = raw.clamp(MIN_CHUNK_BYTES, tuning.max_chunk_bytes.max(MIN_CHUNK_BYTES));
    let count = divide_ceil(total, chunk_size);

    // 只得到一块时，分块不带来收益，如实降级为单流。
    if count <= 1 {
        return ChunkPlan::SingleStream { total: Some(total) };
    }

    let chunks = (0..count)
        .map(|index| {
            let start = index * chunk_size;
            let end = (start + chunk_size - 1).min(total - 1);
            Chunk {
                index: index as usize,
                start,
                end,
            }
        })
        .collect();

    ChunkPlan::Ranged {
        total,
        chunk_size,
        chunks,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn missing_length_and_unsupported_range_degrade_to_single_stream() {
        assert_eq!(
            plan_chunks(None, true, 8),
            ChunkPlan::SingleStream { total: None }
        );
        assert_eq!(
            plan_chunks(Some(100 * MIB), false, 8),
            ChunkPlan::SingleStream {
                total: Some(100 * MIB)
            }
        );
        assert_eq!(
            plan_chunks(Some(100 * MIB), true, 0),
            ChunkPlan::SingleStream {
                total: Some(100 * MIB)
            }
        );
    }

    #[test]
    fn files_below_min_chunk_are_not_split() {
        assert_eq!(
            plan_chunks(Some(MIB - 1), true, 32),
            ChunkPlan::SingleStream {
                total: Some(MIB - 1)
            }
        );
    }

    #[test]
    fn ranged_plan_covers_file_without_gaps_or_overlap() {
        let total = 100 * MIB;
        let plan = plan_chunks(Some(total), true, 32);
        let ChunkPlan::Ranged {
            total: planned_total,
            chunk_size,
            chunks,
        } = plan
        else {
            panic!("expected ranged plan");
        };

        assert_eq!(planned_total, total);
        assert!(chunk_size >= MIN_CHUNK_BYTES && chunk_size <= MAX_CHUNK_BYTES);
        assert!(chunks.len() > 1, "should split into multiple chunks");
        assert_eq!(chunks[0].start, 0);
        assert_eq!(chunks.last().expect("non-empty").end, total - 1);

        for pair in chunks.windows(2) {
            assert_eq!(pair[0].end + 1, pair[1].start, "gap or overlap detected");
        }
        for (i, chunk) in chunks.iter().enumerate() {
            assert_eq!(chunk.index, i);
            assert!(chunk.len() <= MAX_CHUNK_BYTES);
        }
    }

    #[test]
    fn large_file_clamps_chunk_size_to_cap() {
        let plan = plan_chunks(Some(1024 * MIB), true, 8); // 1 GiB, cap=8 → target 16
        let ChunkPlan::Ranged {
            chunk_size, chunks, ..
        } = plan
        else {
            panic!("expected ranged plan");
        };
        // 上限已提到 16 MiB：大文件用更少的块换更少的 TLS 握手。
        assert_eq!(chunk_size, MAX_CHUNK_BYTES);
        assert_eq!(chunks.len(), 64);
    }

    #[test]
    fn tuning_can_reduce_chunk_count_and_raise_cap() {
        let plan = plan_chunks_tuned(
            Some(1024 * MIB),
            true,
            8,
            ChunkTuning {
                chunks_per_connection: 1,
                max_chunk_bytes: 64 * MIB,
            },
        );
        let ChunkPlan::Ranged {
            chunk_size, chunks, ..
        } = plan
        else {
            panic!("expected ranged plan");
        };
        assert_eq!(chunk_size, 64 * MIB);
        assert_eq!(chunks.len(), 16);
    }

    #[test]
    fn single_chunk_plan_degrades() {
        // 1 MiB、cap=1 → 目标 3 块，clamp 后只有 1 块。
        assert_eq!(
            plan_chunks(Some(MIB), true, 1),
            ChunkPlan::SingleStream { total: Some(MIB) }
        );
    }
}
