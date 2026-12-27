//! Rust-only, no C# counterpart (ADR-D-2026-12-27-bursts): the runs of photos taken in a row, and the worker that reads
//! when each listed photo was taken. All on this PC: nothing is sent, stored or written.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::catalog::natural_cmp::compare_natural;
use pr_core::catalog::types::get_extension;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::ignore_case_key;
use pr_core::time::DateTimeUtc;

use crate::coordinators::metadata_index::{CheckedMetadataSource, GATE_SLICE, PreloadGate};
use crate::coordinators::zoom_detail::BackgroundRunner;

/// The longest step between two shots of one run: 2 s in .NET ticks. Capture times have a resolution of 1 s here.
pub const MAX_GAP_TICKS: i64 = 20_000_000;

/// Shots a run needs.
pub const MIN_RUN: usize = 2;

/// Photos read between two progress reports.
const PROGRESS_STEP: usize = 25;

/// One listed photo, as the grouping sees it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BurstPhoto {
    pub path: String,
    /// The other files of its pair, when the list shows them as this one entry.
    pub others: Vec<String>,
    pub camera: Option<String>,
    pub captured: Option<DateTimeUtc>,
    pub unreadable: bool,
}

/// Shots of one camera taken in a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstRun {
    /// When the first shot was taken (camera wall-clock time).
    pub start: DateTimeUtc,
    /// The files of each shot, in the order taken.
    pub frames: Vec<Vec<String>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grouped {
    /// Ordered by time.
    pub runs: Vec<BurstRun>,
    /// Photos left out because no file of their shot says when it was taken (unreadable ones not counted).
    pub without_time: usize,
}

struct Frame {
    files: Vec<String>,
    /// Of the first file that has a capture time.
    taken: Option<(DateTimeUtc, Option<String>)>,
    readable: usize,
}

/// Groups `photos` (in list order). Files of one folder with the same base name are one shot.
pub fn group(photos: &[BurstPhoto]) -> Grouped {
    let mut frames: Vec<Frame> = Vec::new();
    let mut by_key: HashMap<String, usize> = HashMap::new();
    for photo in photos {
        let path = photo.path.as_str();
        let key = ignore_case_key(path.strip_suffix(get_extension(path)).unwrap_or(path));
        let at = *by_key.entry(key).or_insert_with(|| {
            frames.push(Frame {
                files: Vec::new(),
                taken: None,
                readable: 0,
            });
            frames.len() - 1
        });
        let frame = &mut frames[at];
        frame.files.push(photo.path.clone());
        frame.files.extend(photo.others.iter().cloned());
        if !photo.unreadable {
            frame.readable += 1;
        }
        if frame.taken.is_none() {
            frame.taken = photo.captured.map(|at| (at, photo.camera.clone()));
        }
    }

    let mut without_time = 0;
    let mut timed = Vec::new();
    for frame in frames {
        match frame.taken {
            Some((time, camera)) => timed.push((camera, time, frame.files)),
            None => without_time += frame.readable,
        }
    }
    timed.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.1.cmp(&b.1))
            .then_with(|| compare_natural(first_name(&a.2), first_name(&b.2)))
    });

    let mut runs: Vec<BurstRun> = Vec::new();
    // The camera and time of the last shot of the run being built.
    let mut last: Option<(Option<String>, DateTimeUtc)> = None;
    for (camera, time, files) in timed {
        let follows = last
            .as_ref()
            .is_some_and(|(before, at)| *before == camera && time.ticks().saturating_sub(at.ticks()) <= MAX_GAP_TICKS);
        match runs.last_mut().filter(|_| follows) {
            Some(run) => run.frames.push(files),
            None => runs.push(BurstRun {
                start: time,
                frames: vec![files],
            }),
        }
        last = Some((camera, time));
    }
    runs.retain(|run| run.frames.len() >= MIN_RUN);
    runs.sort_by(|a, b| {
        let first = |run: &BurstRun| run.frames.first().map_or("", |files| first_name(files)).to_owned();
        a.start
            .cmp(&b.start)
            .then_with(|| compare_natural(&first(a), &first(b)))
    });
    Grouped { runs, without_time }
}

fn first_name(files: &[String]) -> &str {
    files.first().map_or("", |path| get_file_name(path))
}

/// What a finished read found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BurstsFound {
    pub grouped: Grouped,
    /// Photos whose file could not be read, by the path they were listed with.
    pub unreadable: Vec<String>,
}

/// What `path` is called after `renames`, oldest first.
fn current_path(path: &str, renames: &Mutex<Vec<PathKeyMap>>) -> String {
    let maps = renames.lock().unwrap_or_else(PoisonError::into_inner);
    let mut now = path;
    for map in maps.iter() {
        if let Some(renamed) = map.get(now) {
            now = renamed;
        }
    }
    now.to_owned()
}

/// Reads the capture time of every photo of `photos`, one after another and behind the preload, then groups them.
/// `renames` grows while this runs: a photo is read by the name it has then. `progress` gets the number read, now and
/// then. `None`: cancelled.
pub fn read_bursts(
    source: &dyn CheckedMetadataSource,
    gate: &dyn PreloadGate,
    mut photos: Vec<BurstPhoto>,
    renames: &Mutex<Vec<PathKeyMap>>,
    cancel: &CancelToken,
    progress: &mut dyn FnMut(usize),
) -> Option<BurstsFound> {
    let total = photos.len();
    let mut unreadable = Vec::new();
    for (index, photo) in photos.iter_mut().enumerate() {
        while !gate.wait_idle(GATE_SLICE) {
            if cancel.is_canceled() {
                return None;
            }
        }
        if cancel.is_canceled() {
            return None;
        }
        match source.try_exif(&current_path(&photo.path, renames)) {
            Ok(Some(exif)) => {
                photo.camera = exif.camera;
                photo.captured = exif.captured;
            }
            Ok(None) => {}
            Err(_) => {
                photo.unreadable = true;
                unreadable.push(photo.path.clone());
            }
        }
        let done = index + 1;
        if done % PROGRESS_STEP == 0 && done < total {
            progress(done);
        }
    }
    Some(BurstsFound {
        grouped: group(&photos),
        unreadable,
    })
}

/// What the search needs. The photos are read on `runner` only.
pub struct BurstDeps {
    pub source: Arc<dyn CheckedMetadataSource>,
    pub gate: Arc<dyn PreloadGate>,
    pub runner: Arc<dyn BackgroundRunner>,
}

impl std::fmt::Debug for BurstDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BurstDeps").finish_non_exhaustive()
    }
}

/// What the worker tells. `id` is the number of its search.
#[derive(Debug)]
pub enum BurstEvent {
    Progress {
        id: u64,
        done: usize,
    },
    Done {
        id: u64,
        /// `Err`: the worker panicked. `Ok(None)`: cancelled.
        result: Result<Option<BurstsFound>, ()>,
    },
}
