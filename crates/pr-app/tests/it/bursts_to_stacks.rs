//! The bursts made stacks, another gap without a read, and a run selected out of a collapsed stack. View model and
//! pure functions, the real stack store under a `TempRoot`. Rust-only, no C# counterpart.

use crate::support;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use pr_app::coordinators::bursts::{BurstDeps, BurstRun, stack_parts};
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, PreloadGate};
use pr_app::localization::burst_texts;
use pr_app::viewmodels::main::{BurstsView, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::library::stacks::{Stack, StackStore};
use pr_core::metadata::LabelNames;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::time::DateTimeUtc;
use support::main_env::MainEnv;

/// Whole seconds after a fixed moment.
fn at(seconds: i64) -> DateTimeUtc {
    DateTimeUtc::from_ticks(638_000_000_000_000_000 + seconds * 10_000_000).expect("in range")
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Idle;

impl PreloadGate for Idle {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// Seconds by file name; counts the reads.
struct Source {
    shots: HashMap<String, i64>,
    reads: AtomicUsize,
}

impl CheckedMetadataSource for Source {
    fn stored_label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn try_exif(&self, photo: &str) -> io::Result<Option<ExifMeta>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.shots.get(&MainEnv::leaf(photo)).map(|&seconds| ExifMeta {
            camera: Some("X".to_owned()),
            captured: Some(at(seconds)),
            ..ExifMeta::default()
        }))
    }

    fn try_xmp(
        &self,
        _photo: &str,
        _sidecar: Option<&Path>,
        _names: &LabelNames,
        _embedded: bool,
    ) -> io::Result<XmpMeta> {
        Ok(XmpMeta::default())
    }
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    store: Arc<StackStore>,
    paths: Vec<String>,
}

impl Rig {
    /// `shots` (name, seconds; `None`: no capture time) open in the grid of the workspace, after a search, with the
    /// stacks of `stacks` (indices) made before.
    fn new(shots: &[(&str, Option<i64>)], stacks: &[&[usize]]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let source = Arc::new(Source {
            shots: shots
                .iter()
                .filter_map(|&(name, seconds)| Some((name.to_owned(), seconds?)))
                .collect(),
            reads: AtomicUsize::new(0),
        });
        let runner = env.runner.clone();
        env.vm.set_bursts(BurstDeps {
            source: source.clone(),
            gate: Arc::new(Idle),
            runner,
        });
        let file = env.root.join("data").join("stacks.json");
        let store = Arc::new(StackStore::new(Arc::new(PhysicalFileSystem), file));
        env.vm.set_stack_store(Arc::clone(&store));
        let names: Vec<&str> = shots.iter().map(|&(name, _)| name).collect();
        let (folder, paths) = env.images("album", &names);
        for members in stacks {
            let members: Vec<String> = members.iter().map(|&at| paths[at].clone()).collect();
            assert!(store.group(&members, true).expect("group"));
        }
        env.open(&folder);
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        env.vm.find_bursts();
        env.settle();
        Self {
            env,
            source,
            store,
            paths,
        }
    }

    /// Two runs apart: `b`, `c` and `d`, `e`; `a` has no time.
    fn two_runs(stacks: &[&[usize]]) -> Self {
        Self::new(
            &[
                ("a.jpg", None),
                ("b.jpg", Some(0)),
                ("c.jpg", Some(1)),
                ("d.jpg", Some(100)),
                ("e.jpg", Some(101)),
            ],
            stacks,
        )
    }

    fn view(&self) -> BurstsView {
        self.env.vm.bursts_view().expect("connected")
    }

    fn rows(&self) -> Vec<usize> {
        let result = self.view().result.expect("a result");
        result.rows.iter().map(|row| row.photos).collect()
    }

    fn stack(&mut self) {
        let view = self.view();
        self.env.vm.stack_bursts(view.folder_epoch, view.search);
        self.env.settle();
    }

    fn select(&mut self, at: usize) {
        let view = self.view();
        let run = view.result.as_ref().expect("a result").rows[at].run;
        self.env.vm.select_burst(view.folder_epoch, view.search, run);
        self.env.settle();
    }

    fn selected(&self) -> Vec<String> {
        self.env
            .vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect()
    }

    /// The stored stacks, members by file name.
    fn stored(&self) -> Vec<(Vec<String>, bool)> {
        self.store
            .load()
            .expect("load")
            .into_iter()
            .map(|Stack { members, collapsed }| (members.iter().map(|path| MainEnv::leaf(path)).collect(), collapsed))
            .collect()
    }
}

fn stored(stacks: &[(&[&str], bool)]) -> Vec<(Vec<String>, bool)> {
    stacks
        .iter()
        .map(|(members, collapsed)| (members.iter().map(|name| (*name).to_owned()).collect(), *collapsed))
        .collect()
}

#[test]
fn another_gap_regroups_what_was_read_without_reading_again() {
    let mut rig = Rig::new(
        &[
            ("a.jpg", Some(0)),
            ("b.jpg", Some(1)),
            ("c.jpg", Some(4)),
            ("d.jpg", Some(5)),
            ("e.jpg", Some(14)),
        ],
        &[],
    );
    assert_eq!(rig.view().gap, 2);
    assert_eq!(rig.rows(), [2, 2]);
    let reads = rig.source.reads.load(Ordering::SeqCst);
    let old = rig.view();

    for (gap, rows) in [(5, vec![4]), (10, vec![5]), (1, vec![2, 2])] {
        rig.env.vm.set_burst_gap(gap);
        rig.env.settle();
        assert_eq!(rig.view().gap, gap);
        assert_eq!(rig.rows(), rows, "{gap}");
    }
    assert_eq!(rig.source.reads.load(Ordering::SeqCst), reads);

    // A click on a row of the first grouping does nothing, and a gap that is no choice is not taken.
    rig.env.vm.select_burst(old.folder_epoch, old.search, 0);
    rig.env.settle();
    assert!(rig.selected().is_empty());
    rig.env.vm.set_burst_gap(3);
    assert_eq!(rig.view().gap, 1);

    // Kept for the next search.
    rig.env.vm.set_burst_gap(5);
    rig.env.vm.find_bursts();
    rig.env.settle();
    assert_eq!(rig.rows(), [4]);
}

#[test]
fn the_bursts_become_collapsed_stacks_in_one_write() {
    let mut rig = Rig::two_runs(&[]);
    assert!(rig.view().can_stack);
    let view = rig.view();

    rig.env.vm.stack_bursts(view.folder_epoch, view.search);

    assert_eq!(rig.env.runner.count_of("stacks"), 1);
    // A second click while it is on its way adds nothing.
    rig.env.vm.stack_bursts(view.folder_epoch, view.search);
    assert_eq!(rig.env.runner.count_of("stacks"), 1);
    rig.env.settle();

    assert_eq!(
        rig.stored(),
        stored(&[(&["b.jpg", "c.jpg"], true), (&["d.jpg", "e.jpg"], true)])
    );
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(rig.env.vm.status_text(), burst_texts::stacked("en", 2));

    rig.stack();
    assert_eq!(rig.env.vm.status_text(), burst_texts::nothing_to_stack("en"));

    // The folded photos are still read.
    rig.env.vm.find_bursts();
    rig.env.settle();
    assert_eq!(rig.rows(), [2, 2]);
}

#[test]
fn a_photo_in_a_stack_already_stays_there() {
    let mut rig = Rig::two_runs(&[&[1, 0]]);

    rig.stack();

    // `b` is taken, so `c` is alone in its run.
    assert_eq!(
        rig.stored(),
        stored(&[(&["b.jpg", "a.jpg"], true), (&["d.jpg", "e.jpg"], true)])
    );
    assert_eq!(rig.env.vm.status_text(), burst_texts::stacked("en", 1));
}

#[test]
fn a_run_folded_into_a_stack_is_opened_and_selected() {
    let mut rig = Rig::two_runs(&[&[3, 4]]);
    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(rig.env.vm.photo_badge(&rig.paths[3]).stack.map(|b| b.count), Some(2));

    rig.select(1);

    assert_eq!(rig.env.names(), ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
    assert_eq!(rig.selected(), ["d.jpg", "e.jpg"]);
    assert_eq!(rig.stored(), stored(&[(&["d.jpg", "e.jpg"], false)]));
}

fn run(frames: &[&[&str]]) -> BurstRun {
    BurstRun {
        start: at(0),
        frames: frames
            .iter()
            .map(|files| files.iter().map(|file| (*file).to_owned()).collect())
            .collect(),
    }
}

#[test]
fn a_run_is_cut_by_folder_and_a_part_of_one_shot_is_dropped() {
    let runs = [run(&[&[r"D:\p\1.jpg"], &[r"D:\q\2.jpg"], &[r"D:\P\3.jpg"]])];

    let parts = stack_parts(&runs, &|file| Some(file.to_owned()));

    assert_eq!(parts, [[r"D:\p\1.jpg", r"D:\P\3.jpg"]]);
}

#[test]
fn a_pair_is_one_shot_and_files_that_are_gone_are_left_out() {
    // `a.cr2` belongs to the entry of `a.jpg`; `b` is listed as two entries.
    let entry = |file: &str| match file {
        r"D:\p\a.jpg" | r"D:\p\a.cr2" => Some(r"D:\p\a.jpg".to_owned()),
        r"D:\p\b.jpg" | r"D:\p\b.cr2" => Some(file.to_owned()),
        _ => None,
    };
    let runs = [
        run(&[&[r"D:\p\a.jpg", r"D:\p\a.cr2"], &[r"D:\p\gone.jpg"]]),
        run(&[&[r"D:\p\b.jpg", r"D:\p\b.cr2"], &[r"D:\p\gone.jpg"]]),
    ];
    assert!(stack_parts(&runs, &entry).is_empty(), "one shot is no run");

    let both = [run(&[&[r"D:\p\a.jpg", r"D:\p\a.cr2"], &[r"D:\p\b.jpg", r"D:\p\b.cr2"]])];
    assert_eq!(
        stack_parts(&both, &entry),
        [[r"D:\p\a.jpg", r"D:\p\b.jpg", r"D:\p\b.cr2"]]
    );
}
