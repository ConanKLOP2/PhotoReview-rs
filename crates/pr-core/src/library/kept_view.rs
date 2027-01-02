//! Rust-only (no C# counterpart): the sort and filter the user asked to keep for every folder, `kept-view.json`, shared
//! by every window (see [`json_store`](super::json_store)). Only the conditions that do not belong to one folder:
//! stars, flags and colour labels.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::json_store::{JsonStore, StoreError};
use super::meta::{FlagValue, Stars};
use super::view::{Filter, SortKey, SortSpec};
use crate::abstractions::FileSystem;

const VERSION: u64 = 1;
/// Read on the UI thread at start: it does not wait long for another window.
const LOCK_WAIT: Duration = Duration::from_millis(250);

const SORT_KEYS: [(&str, SortKey); 6] = [
    ("name", SortKey::Name),
    ("captureDate", SortKey::CaptureDate),
    ("rating", SortKey::Rating),
    ("iso", SortKey::Iso),
    ("camera", SortKey::Camera),
    ("lens", SortKey::Lens),
];
const FLAGS: [(&str, FlagValue); 4] = [
    ("pick", FlagValue::Pick),
    ("reject", FlagValue::Reject),
    ("unflagged", FlagValue::Unflagged),
    ("unknown", FlagValue::Unknown),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptView {
    pub on: bool,
    /// Only `ratings`, `flags` and `labels` are kept.
    pub filter: Filter,
    pub sort: Option<SortSpec>,
}

impl KeptView {
    /// Takes over what of a view is kept.
    pub fn remember(&mut self, filter: &Filter, sort: Option<SortSpec>) {
        self.filter = Filter {
            ratings: filter.ratings.clone(),
            flags: filter.flags.clone(),
            labels: filter.labels.clone(),
            ..Filter::default()
        };
        self.sort = sort;
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Document {
    on: bool,
    sort: Option<String>,
    descending: bool,
    ratings: Vec<i64>,
    flags: Vec<String>,
    labels: Vec<Option<String>>,
}

impl From<&KeptView> for Document {
    fn from(view: &KeptView) -> Self {
        Self {
            on: view.on,
            sort: view.sort.and_then(|sort| {
                SORT_KEYS
                    .iter()
                    .find_map(|(name, key)| (*key == sort.key).then(|| (*name).to_owned()))
            }),
            descending: view.sort.is_some_and(|sort| sort.descending),
            ratings: view
                .filter
                .ratings
                .iter()
                .map(|stars| i64::from(stars.value()))
                .collect(),
            flags: view
                .filter
                .flags
                .iter()
                .filter_map(|flag| {
                    FLAGS
                        .iter()
                        .find_map(|(name, value)| (value == flag).then(|| (*name).to_owned()))
                })
                .collect(),
            labels: view.filter.labels.clone(),
        }
    }
}

impl From<Document> for KeptView {
    /// A name this build does not know is left out.
    fn from(document: Document) -> Self {
        let sort = document.sort.and_then(|name| {
            SORT_KEYS
                .iter()
                .find_map(|(other, key)| (*other == name).then_some(*key))
        });
        Self {
            on: document.on,
            filter: Filter {
                ratings: document.ratings.into_iter().map(Stars::from_value).collect(),
                flags: document
                    .flags
                    .iter()
                    .filter_map(|name| {
                        FLAGS
                            .iter()
                            .find_map(|(other, value)| (*other == name.as_str()).then_some(*value))
                    })
                    .collect(),
                labels: document.labels,
                ..Filter::default()
            },
            sort: sort.map(|key| SortSpec {
                key,
                descending: document.descending,
            }),
        }
    }
}

#[derive(Debug)]
pub struct KeptViewStore(JsonStore);

impl KeptViewStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self(JsonStore::new(file_system, path, VERSION).with_lock_wait(LOCK_WAIT))
    }

    /// Off and empty without a file.
    pub fn load(&self) -> Result<KeptView, StoreError> {
        if !self.0.exists() {
            return Ok(KeptView::default());
        }
        Ok(self.0.read_typed::<Document>()?.unwrap_or_default().into())
    }

    /// A preference: a damaged file is written over, a newer one is not.
    pub fn save(&self, view: &KeptView) -> Result<(), StoreError> {
        self.0.replace_typed(&Document::from(view))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_saved_reads_back_and_folder_conditions_are_left_out() {
        let mut view = KeptView {
            on: true,
            ..KeptView::default()
        };
        let filter = Filter {
            cameras: vec!["X".to_owned()],
            ratings: vec![Stars::MAX],
            flags: vec![FlagValue::Pick],
            labels: vec![None],
            ..Filter::default()
        };
        let sort = SortSpec {
            key: SortKey::CaptureDate,
            descending: true,
        };
        view.remember(&filter, Some(sort));
        assert!(view.filter.cameras.is_empty());
        assert_eq!(KeptView::from(Document::from(&view)), view);
    }
}
