//! 续传一致性判定（设计 §3.4 第 8 条 + v1.5「一致性不可验证即降级」）。
//!
//! `.hypernet.part` 旁的元数据绑定初次下载的 ETag / Last-Modified。
//! 续传时若校验器变更则作废已下载分块；无法验证则降级单流，
//! 绝不盲目拼接可能来自不同版本文件的块。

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

    /// 两个校验器可比对时才判定；任一缺失视为"不可验证"。
    ///
    /// 对双方都存在的维度要求严格相等；若只有一方提供某维度，则该维度
    /// 不参与判定（例如服务端首轮返回 ETag、续传只回 Last-Modified）。
    pub fn matches(&self, other: &Validator) -> bool {
        if !self.is_present() || !other.is_present() {
            return false;
        }
        if let (Some(a), Some(b)) = (&self.etag, &other.etag) {
            if a != b {
                return false;
            }
        }
        if let (Some(a), Some(b)) = (&self.last_modified, &other.last_modified) {
            if a != b {
                return false;
            }
        }
        true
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
    if !supports_range || !recorded.is_present() || !current.is_present() {
        return IntegrityDecision::Downgrade;
    }
    if recorded.matches(current) {
        IntegrityDecision::Accept
    } else {
        IntegrityDecision::Discard
    }
}

/// `.hypernet.part` 旁车元数据（骨架结构，落盘路径由调用方决定）。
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
}

impl PartMetadata {
    pub fn is_complete(&self, total_chunks: usize) -> bool {
        total_chunks > 0 && (0..total_chunks).all(|i| self.completed.contains(&i))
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
    fn partial_validator_dimensions_are_ignored() {
        let recorded = Validator::new(Some("\"v1\"".into()), None);
        let current = Validator::new(None, Some("Mon, 01 Jan 2024 00:00:00 GMT".into()));
        assert!(recorded.matches(&current));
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
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        let decoded: PartMetadata = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(decoded, meta);
        assert!(decoded.is_complete(3));
        assert!(!decoded.is_complete(4));
        assert!(!decoded.is_complete(0));
    }
}
