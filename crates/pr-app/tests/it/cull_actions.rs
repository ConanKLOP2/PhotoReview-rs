//! The commands that finish a culling session: the rejected photos go as one batch, Skip tells its count. Rust-only, no
//! C# counterpart. Temporary photos and a fake Recycle Bin only.

use crate::support;

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::EditSource;
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_app::localization::cull_action_texts;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::library::meta::{ExifMeta, FlagValue, XmpMeta};
use pr_core::library::view::Filter;
use pr_core::metadata::{Flag, LabelNames, Replaced, XmpChange};
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

use crate::basic_mode::Edits;

const NAMES: [&str; 5] = ["0.jpg", "1.jpg", "2.jpg", "3.jpg", "4.jpg"];
const RECYCLE: &str = "Feature.File.Cull.RecycleRejected";

/// 1.jpg and 3.jpg are rejected.
struct TwoRejected;

impl MetadataSource for TwoRejected {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let name = MainEnv::leaf(photo);
        let flag = if name == "1.jpg" || name == "3.jpg" {
            FlagValue::Reject
        } else {
            FlagValue::Unflagged
        };
        XmpMeta {
            flag,
            ..XmpMeta::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct NoWrites;

impl MetadataWriter for NoWrites {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Value {
            previous: change.clone(),
            written: change.clone(),
        })
    }
}

fn open() -> (MainEnv, String) {
    let mut env = MainEnv::new();
    env.vm.set_metadata_index(Arc::new(TwoRejected), Arc::new(IdleGate));
    env.vm.set_metadata_writer(Arc::new(NoWrites), true);
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    (env, folder)
}

/// The first choice reads the flags, the second acts.
fn choose_twice(env: &mut MainEnv) {
    env.vm.apply_feature(RECYCLE);
    env.settle();
    env.vm.apply_feature(RECYCLE);
    env.settle();
}

fn recycled(env: &MainEnv) -> Vec<String> {
    env.bin.recycled().iter().map(|path| MainEnv::leaf(path)).collect()
}

#[test]
fn unread_flags_delete_nothing() {
    let (mut env, _) = open();

    env.vm.apply_feature(RECYCLE);

    assert_eq!(env.vm.status_text(), cull_action_texts::reading_flags("en"));
    env.settle();
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn the_rejected_photos_go_after_one_question_and_ctrl_z_brings_them_back() {
    let (mut env, folder) = open();

    choose_twice(&mut env);

    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert_eq!(recycled(&env), ["1.jpg", "3.jpg"]);
    assert_eq!(env.names(), ["0.jpg", "2.jpg", "4.jpg"]);

    env.vm.undo();
    env.settle();
    assert!(Path::new(&folder).join("1.jpg").exists());
    assert!(Path::new(&folder).join("3.jpg").exists());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn a_no_keeps_every_rejected_photo() {
    let (mut env, _) = open();
    env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    choose_twice(&mut env);

    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), NAMES);
}

#[test]
fn a_rejected_photo_hidden_by_a_filter_stays_and_the_question_says_so() {
    let (mut env, folder) = open();
    let filter = Filter {
        names: vec!["1".to_owned(), "2".to_owned()],
        ..Filter::default()
    };
    env.vm.apply_library_view(filter, None);
    env.settle();
    assert_eq!(env.names(), ["1.jpg", "2.jpg"]);

    choose_twice(&mut env);

    let asked = lock(&env.dialog.confirmations).clone();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].1.contains(&cull_action_texts::hidden_stay("en", 1)),
        "{}",
        asked[0].1
    );
    assert_eq!(recycled(&env), ["1.jpg"]);
    assert!(Path::new(&folder).join("3.jpg").exists());
}

/// [`TwoRejected`] whose flag of 1.jpg another program can take back.
struct TakenBack(Arc<AtomicBool>);

impl MetadataSource for TakenBack {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, names: &LabelNames) -> XmpMeta {
        if self.0.load(Ordering::SeqCst) && MainEnv::leaf(photo) == "1.jpg" {
            return XmpMeta::default();
        }
        TwoRejected.xmp(photo, names)
    }
}

#[test]
fn a_flag_taken_back_on_disk_since_it_was_read_keeps_the_photo() {
    let taken_back = Arc::new(AtomicBool::new(false));
    let (mut env, _) = open();
    env.vm
        .set_metadata_index(Arc::new(TakenBack(Arc::clone(&taken_back))), Arc::new(IdleGate));
    env.vm.apply_feature(RECYCLE);
    env.settle();
    taken_back.store(true, Ordering::SeqCst);

    env.vm.apply_feature(RECYCLE);
    env.settle();

    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.vm.status_text(), cull_action_texts::flags_changed("en", 1));

    env.vm.apply_feature(RECYCLE);
    env.settle();

    assert_eq!(recycled(&env), ["3.jpg"]);
}

#[test]
fn skip_says_how_many_photos_were_skipped() {
    let (mut env, _) = open();

    env.vm.skip();
    env.settle();
    env.vm.skip();
    env.settle();

    let said = env.vm.status_text().to_string();
    assert!(said.contains(&cull_action_texts::skipped("en", 2)), "{said}");
}

const MOVE: &str = "Feature.File.Cull.MoveRejected";
const SELECT: &str = "Feature.File.Cull.SelectShown";
const KEEP: &str = "Feature.File.Cull.KeepOne";

/// Keeps every write, by file name.
#[derive(Default)]
struct Writes(Mutex<Vec<(String, XmpChange)>>);

impl MetadataWriter for Writes {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        lock(&self.0).push((MainEnv::leaf(photo), change.clone()));
        Ok(Replaced::Value {
            previous: XmpChange::Flag(Flag::Unflagged),
            written: change.clone(),
        })
    }
}

/// The writes so far by file name; the list is emptied.
fn written(writes: &Writes) -> Vec<(String, Flag)> {
    let mut list: Vec<(String, Flag)> = lock(&writes.0)
        .drain(..)
        .map(|(name, change)| match change {
            XmpChange::Flag(flag) => (name, flag),
            other => panic!("not a flag: {other:?}"),
        })
        .collect();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    list
}

fn flags(list: &[(&str, Flag)]) -> Vec<(String, Flag)> {
    list.iter().map(|&(name, flag)| (name.to_owned(), flag)).collect()
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Default)]
struct Setup {
    workspace: bool,
    /// The flags are the ones of [`TwoRejected`]; without it there is no index.
    no_index: bool,
    rating_off: bool,
    edits: bool,
}

/// `names` in the folder `album`, opened.
fn opened(setup: &Setup, options: EnvOptions, names: &[&str]) -> (MainEnv, Arc<Writes>, String) {
    let mut env = MainEnv::with_options(options);
    let writes = Arc::new(Writes::default());
    if setup.workspace {
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
    } else {
        env.vm
            .set_workspace_store(Arc::new(NoStore), WorkspaceSettings::default());
    }
    if setup.edits {
        env.vm.set_develop(
            Arc::new(Edits) as Arc<dyn EditSource>,
            Arc::new(pr_app::coordinators::develop::render_platform_image),
        );
    }
    if !setup.no_index {
        env.vm.set_metadata_index(Arc::new(TwoRejected), Arc::new(IdleGate));
    }
    env.vm.set_metadata_writer(writes.clone(), !setup.rating_off);
    let (folder, _) = env.images("album", names);
    env.open(&folder);
    (env, writes, folder)
}

fn album(setup: Setup) -> (MainEnv, Arc<Writes>, String) {
    opened(&setup, EnvOptions::default(), &NAMES)
}

/// `(name, text, enabled)` of the culling entries of the "More tools" menu, in order.
fn entries(env: &MainEnv) -> Vec<(String, String, bool)> {
    env.vm
        .feature_menu()
        .iter()
        .flat_map(|menu| &menu.children)
        .filter_map(|item| {
            let name = item.id.strip_prefix("Feature.File.Cull.")?;
            Some((name.to_owned(), item.text.clone(), item.is_enabled))
        })
        .collect()
}

fn entry(name: &str, text: String, enabled: bool) -> (String, String, bool) {
    (name.to_owned(), text, enabled)
}

fn rejected_entries(count: Option<usize>) -> Vec<(String, String, bool)> {
    let enabled = count != Some(0);
    vec![
        entry(
            "RecycleRejected",
            cull_action_texts::recycle_rejected("en", count),
            enabled,
        ),
        entry("MoveRejected", cull_action_texts::move_rejected("en", count), enabled),
    ]
}

/// Reads every flag, as the first choice of a command does.
fn read_flags(env: &mut MainEnv) {
    env.vm.apply_feature(RECYCLE);
    env.settle();
    assert!(lock(&env.dialog.confirmations).is_empty());
}

fn filter_names(env: &mut MainEnv, names: &[&str]) {
    let filter = Filter {
        names: names.iter().map(|&name| name.to_owned()).collect(),
        ..Filter::default()
    };
    env.vm.apply_library_view(filter, None);
    env.settle();
}

fn select_range(env: &mut MainEnv, to: usize) {
    let path = env.vm.catalog().paths()[to].clone();
    let epoch = env.vm.folder_load_epoch();
    env.vm.select_photo(&path, epoch, SelectKind::Range);
    env.settle();
    assert_eq!(env.vm.selected_count(), to + 1);
}

#[test]
fn nothing_open_has_no_entry() {
    let mut env = MainEnv::new();
    env.vm.set_metadata_index(Arc::new(TwoRejected), Arc::new(IdleGate));
    env.vm.set_metadata_writer(Arc::new(NoWrites), true);

    assert!(entries(&env).is_empty());
}

#[test]
fn the_rejected_entries_count_the_rejected_photos_once_the_flags_are_read() {
    let (mut env, _, _) = album(Setup::default());
    assert_eq!(entries(&env), rejected_entries(None));

    read_flags(&mut env);

    assert_eq!(entries(&env), rejected_entries(Some(2)));
}

#[test]
fn without_a_rejected_photo_the_entries_are_disabled_and_the_command_says_why() {
    let (mut env, writes, _) = opened(&Setup::default(), EnvOptions::default(), &["0.jpg", "2.jpg"]);
    read_flags(&mut env);

    assert_eq!(entries(&env), rejected_entries(Some(0)));
    for id in [RECYCLE, MOVE] {
        env.vm.set_status_text("");
        env.vm.apply_feature(id);
        env.settle();
        assert_eq!(env.vm.status_text(), cull_action_texts::no_rejected("en", 0), "{id}");
    }
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(lock(&env.picker.calls).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), ["0.jpg", "2.jpg"]);
    assert!(written(&writes).is_empty());
}

#[test]
fn a_filtered_view_counts_the_shown_rejected_photos_and_offers_to_select_them() {
    let (mut env, _, _) = album(Setup::default());
    read_flags(&mut env);
    filter_names(&mut env, &["1", "2"]);

    let mut expected = rejected_entries(Some(1));
    expected.push(entry("SelectShown", cull_action_texts::select_shown("en", 2), true));
    assert_eq!(entries(&env), expected);

    filter_names(&mut env, &["0", "2"]);
    let mut expected = rejected_entries(Some(0));
    expected.push(entry("SelectShown", cull_action_texts::select_shown("en", 2), true));
    assert_eq!(entries(&env), expected);
    env.vm.apply_feature(RECYCLE);
    env.settle();
    assert_eq!(env.vm.status_text(), cull_action_texts::no_rejected("en", 2));
    assert!(recycled(&env).is_empty());

    // One photo is not a selection.
    filter_names(&mut env, &["1"]);
    assert_eq!(env.names(), ["1.jpg"]);
    assert_eq!(entries(&env), rejected_entries(Some(1)));
}

#[test]
fn the_workspace_layout_does_not_offer_to_select_the_shown_photos() {
    let (mut env, _, _) = album(Setup {
        workspace: true,
        edits: true,
        ..Setup::default()
    });
    read_flags(&mut env);
    filter_names(&mut env, &["1", "2"]);

    // Nothing selected: no Level either, although there is an edit source.
    assert_eq!(env.vm.selected_count(), 0);
    assert_eq!(entries(&env), rejected_entries(Some(1)));
}

#[test]
fn level_needs_both_a_selection_and_a_store_of_edits() {
    for edits in [true, false] {
        let (mut env, _, _) = album(Setup {
            workspace: true,
            edits,
            ..Setup::default()
        });
        env.vm.show_view(WorkspaceView::Grid);
        env.settle();
        read_flags(&mut env);
        assert_eq!(entries(&env), rejected_entries(Some(2)), "{edits}");

        select_range(&mut env, 1);

        let mut expected = rejected_entries(Some(2));
        if edits {
            expected.push(entry("Level", cull_action_texts::level_selected("en"), true));
        }
        assert_eq!(entries(&env), expected, "{edits}");
    }
}

#[test]
fn rating_off_or_no_index_leaves_no_rejected_entry() {
    for (rating_off, no_index) in [(true, false), (false, true)] {
        let (mut env, _, _) = album(Setup {
            rating_off,
            no_index,
            ..Setup::default()
        });
        env.settle();
        assert!(entries(&env).is_empty(), "rating_off {rating_off} no_index {no_index}");
    }
}

#[test]
fn basic_mode_has_no_entry_and_runs_none_of_the_commands() {
    let (mut env, writes, _) = album(Setup::default());
    read_flags(&mut env);
    filter_names(&mut env, &["1", "2"]);
    env.vm.toggle_basic_mode();
    env.settle();
    assert!(env.vm.basic_mode());
    let names = env.names();

    assert!(entries(&env).is_empty());
    for id in [RECYCLE, MOVE, SELECT, KEEP] {
        assert!(env.vm.apply_feature(id).is_empty(), "{id}");
    }
    assert!(env.vm.select_shown_in_grid().is_empty());
    env.settle();
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), names);
    assert_eq!(env.vm.selected_count(), 0);
    assert!(written(&writes).is_empty());
}

/// An Undo of a batch can run in Basic mode: the command stays silent there rather than say it is busy.
#[test]
fn select_shown_in_basic_mode_says_nothing_while_a_batch_is_undone() {
    let (mut env, _, _) = album(Setup::default());
    choose_twice(&mut env);
    env.vm.toggle_basic_mode();
    env.settle();
    assert!(env.vm.basic_mode());
    env.vm.undo();
    env.settle_holding("everything but the batch worker", &["batch-files"], |_| false);
    assert_eq!(env.runner.count_of("batch-files"), 1, "the Undo is under way");
    let status = env.vm.status_text().to_owned();

    assert!(env.vm.select_shown_in_grid().is_empty());

    assert_eq!(env.vm.status_text(), status);
    env.settle();
    assert_eq!(env.names(), NAMES);
}

#[test]
fn rating_off_runs_no_rejected_command_even_by_its_id() {
    let (mut env, writes, folder) = album(Setup::default());
    read_flags(&mut env);
    env.vm.set_rating_enabled(false);
    env.settle();
    let target = env.folder("target");
    *lock(&env.picker.answer) = Some(target.clone());

    for id in [RECYCLE, MOVE] {
        assert!(env.vm.apply_feature(id).is_empty(), "{id}");
        env.settle();
    }

    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(lock(&env.picker.calls).is_empty());
    assert!(recycled(&env).is_empty());
    assert_eq!(env.names(), NAMES);
    for name in NAMES {
        assert!(Path::new(&folder).join(name).exists(), "{name}");
        assert!(!Path::new(&target).join(name).exists(), "{name}");
    }
    assert!(written(&writes).is_empty());
}

#[test]
fn the_rejected_photos_move_to_the_picked_folder_and_ctrl_z_brings_them_back() {
    let (mut env, writes, folder) = album(Setup::default());
    read_flags(&mut env);
    let target = env.folder("target");
    *lock(&env.picker.answer) = Some(target.clone());

    env.vm.apply_feature(MOVE);
    env.settle();

    assert_eq!(lock(&env.picker.calls).len(), 1);
    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert_eq!(env.names(), ["0.jpg", "2.jpg", "4.jpg"]);
    for name in NAMES {
        let moved = name == "1.jpg" || name == "3.jpg";
        assert_eq!(Path::new(&target).join(name).exists(), moved, "{name}");
        assert_eq!(Path::new(&folder).join(name).exists(), !moved, "{name}");
    }
    assert!(recycled(&env).is_empty());

    env.vm.undo();
    env.settle();
    assert_eq!(env.names(), NAMES);
    assert!(!Path::new(&target).join("1.jpg").exists());
    assert!(written(&writes).is_empty());
}

#[test]
fn select_shown_opens_the_grid_with_the_shown_photos_selected() {
    let (mut env, writes, folder) = album(Setup::default());
    filter_names(&mut env, &["1", "2", "4"]);

    env.vm.apply_feature(SELECT);
    env.settle();

    assert_eq!(env.vm.workspace_chrome().settings.layout, LayoutChoice::Workspace);
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Grid);
    assert_eq!(env.vm.selected_count(), 3);
    assert_eq!(
        env.vm
            .selected_photos()
            .iter()
            .map(|path| MainEnv::leaf(path))
            .collect::<Vec<_>>(),
        ["1.jpg", "2.jpg", "4.jpg"]
    );
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(recycled(&env).is_empty());
    for name in NAMES {
        assert!(Path::new(&folder).join(name).exists(), "{name}");
    }
    assert!(written(&writes).is_empty());

    // Already in the workspace layout: it stays there.
    env.vm.select_shown_in_grid();
    env.settle();
    assert_eq!(env.vm.workspace_chrome().settings.layout, LayoutChoice::Workspace);
    assert_eq!(env.vm.selected_count(), 3);
}

const SURVEY: [&str; 5] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];

/// The survey of a.jpg, b.jpg and c.jpg of [`SURVEY`], b.jpg selected.
fn survey(rating_off: bool) -> (MainEnv, Arc<Writes>) {
    let setup = Setup {
        rating_off,
        no_index: true,
        ..Setup::default()
    };
    let (mut env, writes, _) = opened(&setup, EnvOptions::default(), &SURVEY);
    let epoch = env.vm.folder_load_epoch();
    let first = env.vm.catalog().paths()[..3].to_vec();
    for path in &first {
        env.vm.show_photo(path, epoch);
        env.settle();
        env.vm.toggle_survey_mark();
    }
    env.vm.open_survey();
    env.settle();
    assert_eq!(env.vm.survey().cells().len(), 3);
    env.vm.survey_select(1);
    env.settle();
    (env, writes)
}

#[test]
fn keep_this_one_picks_the_selected_photo_and_rejects_the_other_cells() {
    let (mut env, writes) = survey(false);
    assert_eq!(
        entries(&env),
        [entry("KeepOne", cull_action_texts::keep_one("en"), true)]
    );

    env.vm.apply_feature(KEEP);
    env.settle();

    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert_eq!(
        written(&writes),
        flags(&[
            ("a.jpg", Flag::Rejected),
            ("b.jpg", Flag::Picked),
            ("c.jpg", Flag::Rejected),
        ])
    );
    assert!(!env.vm.survey().is_open());
    assert_eq!(
        env.vm
            .presenter()
            .current_presented_path()
            .map(MainEnv::leaf)
            .as_deref(),
        Some("d.jpg")
    );
    assert_eq!(env.names(), SURVEY);
    assert!(recycled(&env).is_empty());

    // One Undo step.
    env.vm.undo();
    env.settle();
    assert_eq!(
        written(&writes),
        flags(&[
            ("a.jpg", Flag::Unflagged),
            ("b.jpg", Flag::Unflagged),
            ("c.jpg", Flag::Unflagged),
        ])
    );
}

#[test]
fn keep_this_one_of_two_photos_rejects_the_other() {
    let setup = Setup {
        no_index: true,
        ..Setup::default()
    };
    let (mut env, writes, _) = opened(&setup, EnvOptions::default(), &SURVEY);
    let epoch = env.vm.folder_load_epoch();
    let first = env.vm.catalog().paths()[..2].to_vec();
    for path in &first {
        env.vm.show_photo(path, epoch);
        env.settle();
        env.vm.toggle_survey_mark();
    }
    env.vm.open_survey();
    env.settle();
    assert_eq!(env.vm.survey().cells().len(), 2);
    env.vm.survey_select(0);
    env.settle();

    env.vm.apply_feature(KEEP);
    env.settle();

    assert_eq!(
        written(&writes),
        flags(&[("a.jpg", Flag::Picked), ("b.jpg", Flag::Rejected)])
    );
}

#[test]
fn a_no_to_keep_this_one_flags_nothing_and_keeps_the_survey() {
    let (mut env, writes) = survey(false);
    env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    env.vm.apply_feature(KEEP);
    env.settle();

    assert_eq!(lock(&env.dialog.confirmations).len(), 1);
    assert!(written(&writes).is_empty());
    assert!(env.vm.survey().is_open());
}

#[test]
fn a_survey_with_rating_off_has_no_entry_and_keep_this_one_flags_nothing() {
    let (mut env, writes) = survey(true);

    assert!(entries(&env).is_empty());
    env.vm.apply_feature(KEEP);
    env.settle();

    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(written(&writes).is_empty());
    assert!(env.vm.survey().is_open());
}

#[test]
fn keep_this_one_outside_the_survey_does_nothing() {
    let (mut env, writes, _) = album(Setup::default());

    assert!(env.vm.apply_feature(KEEP).is_empty());
    env.settle();

    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(written(&writes).is_empty());
}

#[test]
fn keep_this_one_does_not_reject_a_raw_that_shares_the_sidecar_of_the_kept_photo() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::Separate;
        }),
        ..EnvOptions::default()
    };
    let setup = Setup {
        no_index: true,
        ..Setup::default()
    };
    let (mut env, writes, _) = opened(&setup, options, &["a.cr3", "a.jpg"]);
    env.vm.open_survey();
    env.settle();
    assert_eq!(env.vm.survey().cells().len(), 2);

    env.vm.apply_feature(KEEP);
    env.settle();

    assert_eq!(env.vm.status_text(), cull_action_texts::nothing_to_reject("en"));
    assert!(lock(&env.dialog.confirmations).is_empty());
    assert!(written(&writes).is_empty());
    assert!(env.vm.survey().is_open());
}
