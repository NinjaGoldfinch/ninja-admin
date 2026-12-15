//! Storage at a provider: the buckets the owner keeps at Cloudflare R2 (and, one
//! day, at Backblaze B2). This is not the hub's own `[storage]` config table
//! and not its database.
//!
//! One [`StorageRecord`] is one bucket over one [`Period`]. The shape is
//! provider-neutral and lives in the hub, not in the contract crate, because
//! only the hub reads providers and no service ever sends this type. The
//! record derives no `Serialize`: the stored and streamed form is for P4-02.
//!
//! [`crate::sources::cloudflare::r2_records`] builds the records from
//! Cloudflare's three R2 datasets.

use std::collections::BTreeMap;

/// Whose bucket it is. Open to B2 later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Provider {
    /// Cloudflare R2.
    R2,
}

/// A span of time in unix milliseconds, the integer type
/// [`crate::stream::Clock::now_ms`] uses. Half open: `start_ms` is inside it
/// and `end_ms` is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    start_ms: u64,
    end_ms: u64,
}

impl Period {
    /// A period, or `None` unless `start_ms < end_ms`.
    pub fn new(start_ms: u64, end_ms: u64) -> Option<Self> {
        (start_ms < end_ms).then_some(Self { start_ms, end_ms })
    }

    pub fn start_ms(&self) -> u64 {
        self.start_ms
    }

    pub fn end_ms(&self) -> u64 {
        self.end_ms
    }
}

/// Bytes sent out of and into a bucket over a period.
///
/// `download_bytes` is the egress the storage screens mean: bytes read out of
/// the bucket. `upload_bytes` is kept beside it. Both are a **lower bound**:
/// Cloudflare leaves out transfers under 100 KiB from its bandwidth dataset.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Egress {
    pub download_bytes: u64,
    pub upload_bytes: u64,
}

/// One bucket over one period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageRecord {
    pub provider: Provider,
    pub bucket: String,
    /// Stored bytes: payload and metadata. A level, not a flow: the largest
    /// value seen in the period.
    pub bytes: u64,
    /// Stored objects: the largest count seen in the period.
    pub objects: u64,
    /// Requests over the period for each action type, as the provider names
    /// them (for R2, `GetObject`, `PutObject` and so on). Not split into
    /// pricing classes: a screen can derive those from the names.
    pub operations: BTreeMap<String, u64>,
    pub egress: Egress,
    pub period: Period,
}

impl StorageRecord {
    /// All requests, of every action type. Saturates.
    pub fn operations_total(&self) -> u64 {
        self.operations
            .values()
            .fold(0u64, |sum, n| sum.saturating_add(*n))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_needs_start_before_end() {
        assert!(Period::new(1, 2).is_some());
        assert!(Period::new(2, 2).is_none());
        assert!(Period::new(3, 2).is_none());
        let p = Period::new(1, 2).unwrap();
        assert_eq!((p.start_ms(), p.end_ms()), (1, 2));
    }

    #[test]
    fn operations_total_adds_and_saturates() {
        let mut record = StorageRecord {
            provider: Provider::R2,
            bucket: "example-bucket".into(),
            bytes: 0,
            objects: 0,
            operations: BTreeMap::new(),
            egress: Egress::default(),
            period: Period::new(0, 1).unwrap(),
        };
        record.operations.insert("GetObject".into(), 5);
        record.operations.insert("PutObject".into(), 7);
        assert_eq!(record.operations_total(), 12);
        record.operations.insert("X".into(), u64::MAX);
        assert_eq!(record.operations_total(), u64::MAX);
    }
}
