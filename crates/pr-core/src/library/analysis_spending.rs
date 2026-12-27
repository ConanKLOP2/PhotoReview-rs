//! Rust-only, no C# counterpart: what the photo analysis spent on this PC, month by month (UTC), in
//! `analysis-spending.json` ([`AppPaths::analysis_spending_file`](crate::app_paths::AppPaths)). Money is in
//! nano-dollars and every sum saturates. No path, model text or key is in it.
//!
//! ```json
//! {"version": 1,
//!  "months": {"2026-01": {"spent": 6000000, "atMost": 0, "requests": 1}},
//!  "pending": [{"id": "...", "month": "2026-01", "nano": 94604400, "at": "2026-01-01T00:00:00Z"}]}
//! ```
//!
//! A request is reserved at its most before it is sent and settled afterwards; each call checks and writes under one
//! lock of [`JsonStore`], so two windows cannot pass a limit together. A reservation that is never settled counts
//! until its month ends. Unknown fields survive at the top level and in a month.

use std::collections::BTreeMap;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json_store::{JsonStore, StoreError};
use crate::abstractions::FileSystem;
use crate::time::DateTimeUtc;

const VERSION: u64 = 1;
/// The most months that are kept.
pub const MAX_MONTHS: usize = 24;

#[derive(Default, Serialize, Deserialize)]
struct Record {
    #[serde(default)]
    months: BTreeMap<String, Month>,
    #[serde(default)]
    pending: Vec<Pending>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

#[derive(Default, Serialize, Deserialize)]
struct Month {
    /// Known to be billed.
    #[serde(default)]
    spent: u64,
    /// May have been billed.
    #[serde(default, rename = "atMost")]
    at_most: u64,
    #[serde(default)]
    requests: u64,
    #[serde(flatten)]
    other: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct Pending {
    id: String,
    month: String,
    nano: u64,
    at: String,
}

impl Record {
    fn month(&self, key: &str) -> MonthSpending {
        let (spent, at_most) = self
            .months
            .get(key)
            .map_or((0, 0), |month| (month.spent, month.at_most));
        let unconfirmed = self
            .pending
            .iter()
            .filter(|pending| pending.month == key)
            .fold(at_most, |sum, pending| sum.saturating_add(pending.nano));
        MonthSpending { spent, unconfirmed }
    }

    /// The month `key` when `nano` more would pass `limit` there; `None` is no limit.
    fn over(&self, key: &str, nano: u64, limit: Option<u64>) -> Option<MonthSpending> {
        let month = self.month(key);
        let after = month.spent.saturating_add(month.unconfirmed).saturating_add(nano);
        limit.is_some_and(|limit| after > limit).then_some(month)
    }

    /// Drops the oldest months over [`MAX_MONTHS`], with their reservations. Never `keep`, the month being written:
    /// with the clock set back it is the oldest one.
    fn trim(&mut self, keep: &str) {
        while self.months.len() > MAX_MONTHS {
            let Some(gone) = self.months.keys().find(|key| key.as_str() != keep).cloned() else {
                break;
            };
            self.months.remove(&gone);
            self.pending.retain(|pending| pending.month != gone);
        }
    }
}

/// What one month holds, in nano-dollars.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonthSpending {
    /// Known to be billed.
    pub spent: u64,
    /// May have been billed besides: unknown answers and requests that are not settled.
    pub unconfirmed: u64,
}

/// What [`AnalysisSpending::reserve`] and [`AnalysisSpending::raise`] decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reserved {
    Yes,
    /// The limit would be passed; nothing was written. Holds the month as it is.
    Refused(MonthSpending),
}

fn month_key(time: DateTimeUtc) -> String {
    let (year, month, _) = time.date();
    format!("{year:04}-{month:02}")
}

/// The record of `analysis-spending.json`. Every call may read or write; none belongs on the UI thread.
#[derive(Debug)]
pub struct AnalysisSpending {
    store: JsonStore,
}

impl AnalysisSpending {
    /// `path`: `AppPaths::analysis_spending_file`.
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(file_system, path, VERSION),
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// The month of `now`. Without a file it is empty, and nothing is created (no lock file either).
    pub fn month(&self, now: DateTimeUtc) -> Result<MonthSpending, StoreError> {
        if !self.store.exists() {
            return Ok(MonthSpending::default());
        }
        let record = self.store.read_typed::<Record>()?.unwrap_or_default();
        Ok(record.month(&month_key(now)))
    }

    /// Reserves `nano` in the month of `now` under `id`, unless that passes `limit`.
    pub fn reserve(&self, id: &str, now: DateTimeUtc, nano: u64, limit: Option<u64>) -> Result<Reserved, StoreError> {
        let key = month_key(now);
        let mut reserved = Reserved::Yes;
        self.change(|record| {
            if let Some(month) = record.over(&key, nano, limit) {
                reserved = Reserved::Refused(month);
                return false;
            }
            record.months.entry(key.clone()).or_default();
            record.pending.push(Pending {
                id: id.to_owned(),
                month: key.clone(),
                nano,
                at: now.to_json(),
            });
            record.trim(&key);
            true
        })?;
        Ok(reserved)
    }

    /// Adds `extra` to the reservation `id`, for a request that is sent again, under the same check.
    ///
    /// # Errors
    /// Also when the record holds no such reservation any more: what was sent cannot be counted then.
    pub fn raise(&self, id: &str, extra: u64, limit: Option<u64>) -> Result<Reserved, StoreError> {
        let mut reserved = None;
        self.change(|record| {
            let Some(at) = record.pending.iter().position(|pending| pending.id == id) else {
                return false;
            };
            let Some(key) = record.pending.get(at).map(|pending| pending.month.clone()) else {
                return false;
            };
            if let Some(month) = record.over(&key, extra, limit) {
                reserved = Some(Reserved::Refused(month));
                return false;
            }
            let Some(pending) = record.pending.get_mut(at) else {
                return false;
            };
            pending.nano = pending.nano.saturating_add(extra);
            reserved = Some(Reserved::Yes);
            true
        })?;
        reserved.ok_or_else(|| StoreError::Io(io::Error::from(io::ErrorKind::NotFound)))
    }

    /// Ends the reservation `id` and books what is `sure` and what `at_most` may have been billed besides, in the month
    /// of the reservation. An id that is not reserved changes nothing.
    pub fn settle(&self, id: &str, sure: u64, at_most: u64) -> Result<(), StoreError> {
        self.change(|record| {
            let Some(at) = record.pending.iter().position(|pending| pending.id == id) else {
                return false;
            };
            let pending = record.pending.remove(at);
            let month = record.months.entry(pending.month).or_default();
            month.spent = month.spent.saturating_add(sure);
            month.at_most = month.at_most.saturating_add(at_most);
            if sure > 0 || at_most > 0 {
                month.requests = month.requests.saturating_add(1);
            }
            true
        })
    }

    fn change(&self, change: impl FnOnce(&mut Record) -> bool) -> Result<(), StoreError> {
        self.store.update_typed::<Record>(|record| {
            // The store writes its own.
            record.other.remove("version");
            change(record)
        })
    }
}
