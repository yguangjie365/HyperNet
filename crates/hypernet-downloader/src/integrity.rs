//! 续传一致性判定（设计 §3.4 第 8 条 + v1.5「一致性不可验证即降级」）。
//!
//! `.hypernet.part` 旁的元数据绑定初次下载的 ETag / Last-Modified。
//! 续传时若校验器变更则作废已下载分块；无法验证则降级单流，
//! 绝不盲目拼接可能来自不同版本文件的块。

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Validator {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
}

impl Validator {
    pub fn new(etag: Option<String>, last_modified: Option<String>) -> Self {
        Self {
            etag,
            last_modified,
        }
    }

    pub fn is_present(&self) -> bool {
        self.etag.is_some() || self.last_modified.is_some()
    }

    /// 强 ETag（RFC 9110 §8.8.3：不以 `W/` 开头）才可跨会话续传。
    /// 弱 ETag 语义为"语义等价但字节可能不同"，不得作为 If-Range 校验器。
    pub fn strong_etag(&self) -> Option<&str> {
        self.etag.as_deref().map(str::trim).filter(|e| {
            !e.as_bytes()
                .get(..2)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"W/"))
        })
    }

    /// 是否只携带弱 ETag（无强 ETag、无 Last-Modified 兜底）。
    pub fn is_weak_only(&self) -> bool {
        self.strong_etag().is_none()
            && self.etag.is_some()
            && self.last_modified.is_none()
    }

    /// T-27：两个校验器是否至少有一个双方均存在的可比对维度。
    pub fn can_compare(&self, other: &Validator) -> bool {
        (self.etag.is_some() && other.etag.is_some())
            || (self.last_modified.is_some() && other.last_modified.is_some())
    }

    /// 两个校验器可比对时才判定；任一缺失视为"不可验证"。
    ///
    /// 对双方都存在的维度要求严格相等；若只有一方提供某维度，则该维度
    /// 不参与判定（例如服务端首轮返回 ETag、续传只回 Last-Modified）。
    ///
    /// T-27：必须至少有**一个双方均存在的维度**参与比较。若两个维度都
    /// 只有单侧存在（如旧 meta 仅有强 ETag、新探测仅有 Last-Modified），
    /// 则没有任何可比对的依据，返回 false，由 `decide_resume` 降级单流，
    /// 避免拼接不兼容的磁盘字节。
    pub fn matches(&self, other: &Validator) -> bool {
        if !self.is_present() || !other.is_present() {
            return false;
        }
        let mut compared = false;
        if let (Some(a), Some(b)) = (&self.etag, &other.etag) {
            compared = true;
            if a != b {
                return false;
            }
        }
        if let (Some(a), Some(b)) = (&self.last_modified, &other.last_modified) {
            compared = true;
            if a != b {
                return false;
            }
        }
        compared
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrityDecision {
    /// 校验器一致，可安全拼接已下载分块。
    Accept,
    /// 校验器变更，作废已下载分块并从头重下。
    Discard,
    /// 无可靠校验器或不支持 Range，降级单流。
    Downgrade,
}

/// 续传判定入口。顺序：Range 能力 → 校验器可验证性 → 一致性。
pub fn decide_resume(
    recorded: &Validator,
    current: &Validator,
    supports_range: bool,
) -> IntegrityDecision {
    // T-27：没有公共可比对维度属「无法验证」，降级单流；与「校验器已变更」
    // （Discard 全量重下）语义不同，必须在 matches 之前单独判定。
    if !supports_range
        || !recorded.is_present()
        || !current.is_present()
        || !recorded.can_compare(current)
    {
        return IntegrityDecision::Downgrade;
    }
    // P2-03：弱 ETag 不跨会话续传。若只有弱 ETag（无 Last-Modified 兜底），
    // 即使双方字符串相同也不可据此拼接磁盘字节，必须降级单流。
    if recorded.is_weak_only() {
        return IntegrityDecision::Downgrade;
    }
    if recorded.matches(current) {
        IntegrityDecision::Accept
    } else {
        IntegrityDecision::Discard
    }
}

/// `.hypernet.part` 旁车元数据（落盘路径由调用方决定）。
///
/// v4.19 起借鉴 Plexo `savedProgress.ts`：按出口记录每块的**已验证字节数**，
/// 使续传能只重下未完成块；`progress` 缺省时保持旧 meta 可解析。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartMetadata {
    pub version: u32,
    /// 重定向链末端的最终 URL。
    pub final_url: String,
    pub total_bytes: u64,
    pub chunk_size: u64,
    pub validator: Validator,
    /// 已完成块索引；判定用 `contains`，写入侧需去重。
    pub completed: Vec<usize>,
    /// 按出口 IP 记录每块已交付字节（键为 `--interface` 源 IP，空串=默认路由）。
    /// 每块累加和等于其长度时视为完成；块索引与 `plan_chunks` 的切片一致。
    #[serde(default)]
    pub progress: BTreeMap<String, Vec<u64>>,
    /// 所有块完成（长度未知时无法按字节判定，用此标志）。
    #[serde(default)]
    pub complete: bool,
}

impl PartMetadata {
    pub fn is_complete(&self, total_chunks: usize) -> bool {
        self.complete
            || (total_chunks > 0 && (0..total_chunks).all(|i| self.completed.contains(&i)))
    }

    /// 按块+出口恢复进度：返回可跳过的块索引集合。
    ///
    /// 与 Plexo `restoreBlocks` 一致：任何一列长度与块数不符、字节数超出块长、
    /// 或累加和不足（未验证的未完成块）都不作为已完成。校验器变更由
    /// [`decide_resume`] 在外层判定，不在此处信任磁盘上的字节。
    pub fn resumable_chunks(
        &self,
        current: &Validator,
        supports_range: bool,
        chunk_count: usize,
        chunk_size: u64,
    ) -> Vec<usize> {
        if decide_resume(&self.validator, current, supports_range) != IntegrityDecision::Accept {
            return Vec::new();
        }
        if self.final_url.is_empty() || chunk_count == 0 || self.total_bytes == 0 {
            return Vec::new();
        }
        // v4.82（R4-06）：布局必须完全一致。只比块数不够——500 MiB 文件在
        // 1 出口(16 MiB×32) 与 2 出口(15.625 MiB×32) 下块数相同但切片错位。
        // 旧 meta（硬编码 chunk_size=1 MiB）大多会在这里被拒绝，整盘重下，
        // 这是安全侧优先的正确取舍。
        if self.chunk_size == 0 || self.chunk_size != chunk_size {
            return Vec::new();
        }
        let mut sums = vec![0u64; chunk_count];
        for (ip, column) in &self.progress {
            let _ = ip;
            if column.len() != chunk_count {
                return Vec::new();
            }
            for (i, bytes) in column.iter().enumerate() {
                sums[i] = sums[i].saturating_add(*bytes);
            }
        }
        (0..chunk_count)
            .filter(|&i| {
                // 已验证字节数达到块长才可跳过；块长由 total/chunk_size 推得。
                let start = i as u64 * self.chunk_size;
                if start >= self.total_bytes {
                    return false;
                }
                let len = self.chunk_size.min(self.total_bytes - start);
                sums[i] >= len
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_validators_are_not_verifiable() {
        let empty = Validator::new(None, None);
        assert!(!empty.is_present());
        assert!(!empty.matches(&Validator::new(Some("v1".into()), None)));
        assert_eq!(
            decide_resume(&empty, &empty, true),
            IntegrityDecision::Downgrade
        );
    }

    #[test]
    fn matching_etag_allows_resume() {
        let recorded = Validator::new(Some("\"abc\"".into()), None);
        let current = Validator::new(Some("\"abc\"".into()), None);
        assert!(recorded.matches(&current));
        assert_eq!(
            decide_resume(&recorded, &current, true),
            IntegrityDecision::Accept
        );
    }

    #[test]
    fn changed_validator_discards_chunks() {
        let recorded = Validator::new(Some("\"v1\"".into()), Some("Mon, 01 Jan 2024 00:00:00 GMT".into()));
        let current = Validator::new(Some("\"v2\"".into()), Some("Mon, 01 Jan 2024 00:00:00 GMT".into()));
        assert!(!recorded.matches(&current));
        assert_eq!(
            decide_resume(&recorded, &current, true),
            IntegrityDecision::Discard
        );
    }

    #[test]
    fn t27_no_common_validator_dimension_downgrades() {
        // T-27：旧 meta 只有强 ETag、新探测只有 Last-Modified 时没有任何
        // 可比对维度，必须视为不可验证，降级单流而非误判可续传。
        let recorded = Validator::new(Some("\"v1\"".into()), None);
        let current = Validator::new(None, Some("Mon, 01 Jan 2024 00:00:00 GMT".into()));
        assert!(!recorded.matches(&current));
        assert_eq!(
            decide_resume(&recorded, &current, true),
            IntegrityDecision::Downgrade
        );
    }

    #[test]
    fn shared_dimension_still_matches() {
        // 有一个公共维度时仍可正常判定，不受 T-27 收紧影响。
        let with_date = Validator::new(Some("\"v1\"".into()), Some("date-a".into()));
        let etag_only = Validator::new(Some("\"v1\"".into()), None);
        assert!(with_date.matches(&etag_only));
        assert_eq!(
            decide_resume(&with_date, &etag_only, true),
            IntegrityDecision::Accept
        );
    }

    #[test]
    fn p2_03_strong_etag_only_and_weak_never_resumes() {
        let strong = Validator::new(Some("\"abc\"".into()), None);
        let weak = Validator::new(Some("W/\"abc\"".into()), None);
        assert_eq!(strong.strong_etag(), Some("\"abc\""));
        assert_eq!(weak.strong_etag(), None);
        assert!(weak.is_weak_only());
        assert!(!strong.is_weak_only());
        // 弱 ETag 即使与记录一致，也不允许跨会话续传。
        assert_eq!(
            decide_resume(&weak, &weak, true),
            IntegrityDecision::Downgrade
        );
        // 弱 ETag + Last-Modified 时按可比对维度降级判定（不阻断）。
        let weak_with_date = Validator::new(
            Some("W/\"abc\"".into()),
            Some("Mon, 01 Jan 2024 00:00:00 GMT".into()),
        );
        assert!(!weak_with_date.is_weak_only());
    }

    #[test]
    fn range_unsupported_always_downgrades() {
        let v = Validator::new(Some("\"v1\"".into()), None);
        assert_eq!(
            decide_resume(&v, &v, false),
            IntegrityDecision::Downgrade
        );
    }

    #[test]
    fn part_metadata_round_trip_and_completion() {
        let meta = PartMetadata {
            version: 1,
            final_url: "https://example.com/final.zip".into(),
            total_bytes: 100,
            chunk_size: 10,
            validator: Validator::new(Some("\"v1\"".into()), None),
            completed: vec![0, 1, 2],
            progress: BTreeMap::new(),
            complete: false,
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        let decoded: PartMetadata = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, meta);
        assert!(decoded.is_complete(3));
        assert!(!decoded.is_complete(4));
        assert!(!decoded.is_complete(0));
    }

    #[test]
    fn legacy_meta_without_progress_still_parses() {
        let json = r#"{"version":1,"final_url":"https://x","total_bytes":100,
            "chunk_size":10,"validator":{"etag":"\"v1\""},"completed":[]}"#;
        let meta: PartMetadata = serde_json::from_str(json).expect("legacy parse");
        assert!(meta.progress.is_empty());
        assert!(!meta.complete);
    }

    #[test]
    fn resumable_chunks_only_full_verified_blocks() {
        let v = Validator::new(Some("\"v1\"".into()), None);
        let mut progress = BTreeMap::new();
        // 双出口：块0 两路合计 10（满），块1 只有 6（不满），块2 满。
        progress.insert("192.168.1.2".into(), vec![6u64, 6, 10]);
        progress.insert("10.0.0.5".into(), vec![4u64, 0, 0]);
        let meta = PartMetadata {
            version: 1,
            final_url: "https://x/f".into(),
            total_bytes: 30,
            chunk_size: 10,
            validator: v.clone(),
            completed: vec![0, 2],
            progress,
            complete: false,
        };
        assert_eq!(meta.resumable_chunks(&v, true, 3, 10), vec![0, 2]);
        // 校验器变更：全部作废。
        let changed = Validator::new(Some("\"v2\"".into()), None);
        assert!(meta.resumable_chunks(&changed, true, 3, 10).is_empty());
        // 列长度不符：防御性作废。
        let mut bad = meta.clone();
        bad.progress.insert("10.0.0.5".into(), vec![4u64]);
        assert!(bad.resumable_chunks(&v, true, 3, 10).is_empty());
    }
    #[test]
    fn resumable_chunks_rejects_layout_mismatch() {
        let v = Validator::new(Some("\"v1\"".into()), None);
        let mut progress = BTreeMap::new();
        // 16 MiB 块只下了 2 MiB：旧实现用 meta 硬编码 1 MiB 算块长，
        // 会误判为「已完成」而跳过，留下 14 MiB 零洞。
        progress.insert("ip".to_string(), vec![2u64 * 1024 * 1024, 0]);
        let meta = PartMetadata {
            version: 1,
            final_url: "https://x/f".into(),
            total_bytes: 32 * 1024 * 1024,
            chunk_size: 16 * 1024 * 1024,
            validator: v.clone(),
            completed: vec![],
            progress: progress.clone(),
            complete: false,
        };
        assert!(
            meta.resumable_chunks(&v, true, 2, 16 * 1024 * 1024).is_empty(),
            "部分下载的块不得因旧式 1 MiB 块长被误判为完成"
        );
        // 块数与总长相同但块长不同（出口数变化）→ 布局不一致，拒绝续传。
        assert!(
            meta.resumable_chunks(&v, true, 2, 8 * 1024 * 1024).is_empty(),
            "布局不一致必须整盘重下，不能按旧索引跳块"
        );
        // 满块则允许跳过。
        progress.insert("ip".to_string(), vec![16u64 * 1024 * 1024, 0]);
        let full = PartMetadata { progress, ..meta };
        assert_eq!(
            full.resumable_chunks(&v, true, 2, 16 * 1024 * 1024),
            vec![0]
        );
    }
}
