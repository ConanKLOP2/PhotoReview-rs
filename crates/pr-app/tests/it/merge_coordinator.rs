//! Rust-only: `run_merge` takes the stored quarter turn of each photo, and nothing else of its edit, before the merger.

use std::sync::{Mutex, PoisonError};

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource};
use pr_app::coordinators::merge::{
    MergeCandidate, MergeFailure, MergeOptions, MergeRequest, MergeStage, Merged, Merger, run_merge,
};
use pr_core::abstractions::FileStat;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::develop::Geometry;

fn look(turns: i32) -> EditLook {
    EditLook {
        geometry: Geometry {
            turns,
            straighten: 0,
            ..Geometry::default()
        },
        ..EditLook::default()
    }
}

/// `b` is turned, `broken` cannot be read, the rest have no edit.
struct Edits;

impl EditSource for Edits {
    fn lookup(&self, photo: &str) -> EditAnswer {
        match photo {
            "b" => EditAnswer::Edit(look(3)),
            "broken" => EditAnswer::Unreadable,
            _ => EditAnswer::Unchanged,
        }
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not used".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Err(StoreError::Damaged)
    }
}

#[derive(Default)]
struct Recorder(Mutex<Vec<MergeRequest>>);

impl Recorder {
    fn turns(&self) -> Vec<Vec<i32>> {
        let requests = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        requests
            .iter()
            .map(|request| request.photos.iter().map(|photo| photo.turns).collect())
            .collect()
    }
}

impl Merger for Recorder {
    fn merge(
        &self,
        request: &MergeRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.clone());
        Err(MergeFailure::NoFreeName)
    }
}

fn candidate(path: &str, unsaved: Option<EditLook>) -> MergeCandidate {
    MergeCandidate {
        path: path.to_owned(),
        stat: FileStat {
            length: 1,
            last_write_utc: DateTimeUtc::MIN,
        },
        unsaved,
    }
}

fn run(merger: &Recorder, photos: Vec<MergeCandidate>, cancel: &CancelToken) -> Result<Merged, MergeFailure> {
    run_merge(merger, Some(&Edits), photos, MergeOptions::default(), cancel, &|_| {})
}

#[test]
fn each_photo_gets_its_stored_or_unsaved_quarter_turn() {
    let merger = Recorder::default();
    let photos = vec![
        candidate("a", None),
        candidate("b", None),
        candidate("broken", Some(look(1))),
    ];

    let result = run(&merger, photos, &CancelToken::new());

    assert_eq!(result, Err(MergeFailure::NoFreeName));
    assert_eq!(merger.turns(), [[0, 3, 1]]);
}

#[test]
fn an_unreadable_edit_is_reported_and_nothing_is_merged() {
    let merger = Recorder::default();
    let photos = vec![candidate("a", None), candidate("broken", None)];

    let result = run(&merger, photos, &CancelToken::new());

    assert_eq!(result, Err(MergeFailure::EditUnreadable));
    assert!(merger.turns().is_empty());
}

#[test]
fn a_canceled_job_does_not_reach_the_merger() {
    let merger = Recorder::default();
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = run(&merger, vec![candidate("a", None), candidate("b", None)], &cancel);

    assert_eq!(result, Err(MergeFailure::Canceled));
    assert!(merger.turns().is_empty());
}
