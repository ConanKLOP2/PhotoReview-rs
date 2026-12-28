//! Stacks in the workspace list: the layer over the filtered view, its commands and what the commands leave alone.
//! Real files under a `TempRoot`, the real stack store, a fake Recycle Bin. Rust-only, no C# counterpart.

use crate::support;

use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::localization::stack_texts;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::stacks::{Stack, StackStore};
use pr_core::library::view::{Filter, SortKey, SortSpec};
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::MainEnv;

const WRITE: &str = "metadata-write";
const INDEX: &str = "metadata-index";
const FOUR: [&str; 4] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"];

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Writer;

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        _change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }
}

/// Five stars for every photo but `d.jpg`.
struct Source;

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let stars = if MainEnv::leaf(photo) == "d.jpg" { 0 } else { 5 };
        XmpMeta {
            rating: Stars::from_value(stars),
            flag: FlagValue::Unflagged,
            ..Default::default()
        }
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

struct Rig {
    env: MainEnv,
    store: Arc<StackStore>,
    folder: String,
    paths: Vec<String>,
}

impl Rig {
    /// A folder of `files` in the workspace layout with the stacks of `stacks` (indices, top first), not opened yet.
    fn unopened(files: &[&str], stacks: &[(&[usize], bool)]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        env.vm.set_metadata_index(Arc::new(Source), Arc::new(IdleGate));
        env.vm.set_metadata_writer(Arc::new(Writer), true);
        let file = env.root.join("data").join("stacks.json");
        let store = Arc::new(StackStore::new(Arc::new(PhysicalFileSystem), file));
        env.vm.set_stack_store(Arc::clone(&store));
        let (folder, paths) = env.images("album", files);
        for (members, collapsed) in stacks {
            let members: Vec<String> = members.iter().map(|&at| paths[at].clone()).collect();
            assert!(store.group(&members, *collapsed).expect("group"));
        }
        Self {
            env,
            store,
            folder,
            paths,
        }
    }

    fn with(files: &[&str], stacks: &[(&[usize], bool)]) -> Self {
        let mut rig = Self::unopened(files, stacks);
        rig.env.open(&rig.folder);
        rig
    }

    fn listed(&self) -> Vec<String> {
        self.env.names()
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    /// `(count, position, collapsed)` of the cell of the photo `at`.
    fn badge(&self, at: usize) -> Option<(u16, u16, bool)> {
        self.env
            .vm
            .photo_badge(&self.paths[at])
            .stack
            .map(|badge| (badge.count, badge.position, badge.collapsed))
    }

    fn show(&mut self, at: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.show_photo(&self.paths[at], epoch);
        self.env.settle();
    }

    fn toggle_selected(&mut self, at: usize) {
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.select_photo(&self.paths[at], epoch, SelectKind::Toggle);
        self.env.settle();
    }

    fn menu(&mut self, name: &str) {
        self.env.vm.apply_feature(&format!("Feature.File.Stacks.{name}"));
        self.env.settle();
    }

    fn key(&mut self, key: FeatureKey) {
        self.env.vm.apply_feature_command(ReviewCommand::feature(key));
        self.env.settle();
    }

    fn recycle(&mut self) {
        self.env.vm.recycle();
        self.env.settle();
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

fn not_changed(count: usize) -> String {
    stack_texts::not_changed("en", count)
}

#[test]
fn a_collapsed_stack_is_one_cell_and_not_a_filter() {
    let rig = Rig::with(&FOUR, &[(&[1, 2], true)]);

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(rig.badge(1), Some((2, 1, true)));
    assert_eq!(rig.badge(0), None);
    assert_eq!(rig.env.vm.library_view(), None);
    let state = rig.env.vm.library_menu_state().expect("menu state");
    assert_eq!((state.shown, state.total), (4, 4));
}

#[test]
fn deleting_the_top_promotes_the_next_and_undo_restores_the_collapsed_stack() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    rig.show(1);

    rig.recycle();

    assert_eq!(rig.listed(), ["a.jpg", "c.jpg", "d.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&not_changed(1)), "{status}");

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.badge(1), Some((2, 1, true)));
}

#[test]
fn deleting_the_only_cell_leaves_the_other_member_and_reports_no_filter() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg"], &[(&[0, 1], true)]);
    assert_eq!(rig.listed(), ["a.jpg"]);

    rig.recycle();

    assert_eq!(rig.listed(), ["b.jpg"]);
    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.badge(1), None);
    assert_eq!(rig.env.vm.library_view(), None);
    let status = rig.env.vm.status_text();
    let dropped = feature_texts::english(FeatureText::FilterDropped);
    assert!(!status.contains(&dropped), "{status}");
}

#[test]
fn a_batch_delete_touches_the_shown_photos_only_and_says_so() {
    let mut rig = Rig::with(&FOUR, &[(&[0, 1], true)]);
    rig.toggle_selected(2);
    assert_eq!(rig.env.vm.selected_count(), 2);

    rig.recycle();

    assert_eq!(rig.listed(), ["b.jpg", "d.jpg"]);
    assert!(std::path::Path::new(&rig.paths[1]).is_file(), "folded away");
    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&not_changed(1)), "{status}");
}

#[test]
fn a_rating_of_a_collapsed_stack_says_how_many_photos_it_left_alone() {
    let mut rig = Rig::with(&FOUR, &[(&[0, 1, 2], true)]);

    rig.env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&not_changed(2)), "{status}");
}

#[test]
fn a_filter_folds_what_it_shows_and_clearing_it_keeps_the_stack() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };

    rig.env.vm.apply_library_view(filter.clone(), None);
    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg"]);
    assert_eq!(rig.env.vm.library_view(), Some((&filter, None)));
    let state = rig.env.vm.library_menu_state().expect("menu state");
    assert_eq!((state.shown, state.total), (3, 4));

    rig.env.vm.clear_library_view();
    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn a_sort_places_a_collapsed_stack_by_its_top() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    let sort = SortSpec {
        key: SortKey::Name,
        descending: true,
    };

    rig.env.vm.apply_library_view(Filter::default(), Some(sort));
    rig.env.settle();

    assert_eq!(rig.listed(), ["d.jpg", "b.jpg", "a.jpg"]);
}

#[test]
fn a_hidden_photo_opened_by_name_opens_its_stack_for_that_load() {
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg", "c.jpg"], &[(&[0, 1, 2], true)]);

    rig.env.open_at(&rig.folder, &rig.paths[2]);

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
    assert!(rig.stored()[0].1, "nothing is written");
}

#[test]
fn showing_a_folded_away_photo_opens_its_stack() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg", "c.jpg"], &[(&[0, 1, 2], true)]);
    assert_eq!(rig.listed(), ["a.jpg"]);

    rig.show(2);

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn classic_shows_every_photo_and_the_workspace_folds_them_again() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);

    rig.env.vm.switch_layout();
    rig.env.settle();

    assert_eq!(rig.listed(), FOUR);
    assert_eq!(rig.badge(1), None);

    rig.env.vm.switch_layout();
    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
}

#[test]
fn an_arranged_list_is_not_applied_again() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    let version = rig.env.vm.catalog().structural_version();

    for _ in 0..3 {
        rig.env.pump();
    }
    rig.menu("CollapseAll");

    assert_eq!(rig.env.vm.catalog().structural_version(), version);
}

#[test]
fn group_toggle_set_top_and_unstack_change_the_store_and_the_list() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg", "c.jpg"], &[]);
    rig.toggle_selected(1);

    rig.key(FeatureKey::StackGroup);

    assert_eq!(rig.stored(), [(vec!["a.jpg".to_owned(), "b.jpg".to_owned()], true)]);
    assert_eq!(rig.listed(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.selected_count(), 0);

    rig.key(FeatureKey::StackToggle);
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.badge(1), Some((2, 2, false)));

    rig.show(1);
    rig.key(FeatureKey::StackTop);
    assert_eq!(rig.listed(), ["b.jpg", "a.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "b.jpg");

    rig.key(FeatureKey::StackUngroup);
    assert!(rig.stored().is_empty());
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.badge(1), None);
}

#[test]
fn a_photo_leaves_its_stack_and_every_stack_opens_and_collapses() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg", "c.jpg"], &[(&[0, 1, 2], false)]);

    rig.menu("Remove");
    assert_eq!(rig.stored(), [(vec!["b.jpg".to_owned(), "c.jpg".to_owned()], false)]);

    rig.menu("CollapseAll");
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg"]);

    rig.menu("OpenAll");
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
}

#[test]
fn selecting_a_collapsed_stack_opens_it_and_selects_all_of_it() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg", "c.jpg"], &[(&[0, 1], true)]);

    rig.menu("Select");

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.selected_count(), 2);
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_stack_needs_two_photos() {
    let mut rig = Rig::with(&FOUR, &[]);

    rig.menu("Group");

    assert_eq!(rig.env.vm.status_text(), stack_texts::need_two("en"));
    assert!(rig.stored().is_empty());
}

#[test]
fn a_running_rating_batch_keeps_the_list_until_it_is_written() {
    let mut rig = Rig::with(&FOUR, &[(&[2, 3], false)]);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();
    rig.toggle_selected(1);
    rig.env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);

    rig.env.vm.apply_feature("Feature.File.Stacks.CollapseAll");
    rig.env.settle_holding("everything but the writes", &[WRITE], |_| false);

    assert_eq!(rig.listed(), FOUR);

    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(rig.env.vm.selected_count(), 2);
}

#[test]
fn duplicate_cleanup_checks_the_shown_photos_only_and_says_so() {
    let mut rig = Rig::with(&["a.jpg", "a (1).jpg", "a (2).jpg"], &[(&[0, 2], true)]);

    rig.env.vm.remove_duplicates(true);
    rig.env.settle();

    assert!(!std::path::Path::new(&rig.paths[1]).exists(), "the shown copy");
    assert!(std::path::Path::new(&rig.paths[2]).exists(), "folded away");
    let notice = feature_texts::english(FeatureText::CleanupShownOnly { shown: 2, total: 3 });
    let status = rig.env.vm.status_text();
    assert!(status.contains(&notice), "{status}");
}

#[test]
fn a_list_over_folders_stacks_photos_of_one_folder_only() {
    let mut rig = Rig::with(&["a.jpg", "b.jpg"], &[]);
    let (_, others) = rig.env.images("two", &["c.jpg"]);
    let collections = Arc::new(CollectionStore::new(
        Arc::new(PhysicalFileSystem),
        rig.env.root.join("data").join("collections.json"),
    ));
    let mut members = rig.paths.clone();
    members.extend(others.clone());
    collections.add("Trip", &members).expect("collection");
    rig.env.vm.set_collection_store(collections);
    // The collections are read when a folder opens.
    rig.env.open(&rig.folder);
    rig.env.vm.open_collection_everywhere("Trip");
    rig.env.settle();
    assert_eq!(rig.listed().len(), 3);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.vm.select_all_shown();
    rig.env.settle();

    rig.menu("Group");
    assert_eq!(rig.env.vm.status_text(), stack_texts::one_folder("en"));
    assert!(rig.stored().is_empty());

    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&others[0], epoch, SelectKind::Toggle);
    rig.env.settle();
    rig.menu("Group");

    assert_eq!(rig.stored().len(), 1);
    assert_eq!(rig.listed().len(), 2);
}

#[test]
fn the_menu_and_the_sentence_are_in_both_languages() {
    let rig = Rig::with(&FOUR, &[(&[0, 1], true)]);
    for (vietnamese, title) in [(false, "Stacks"), (true, "Stack ảnh")] {
        rig.env.format.use_language(vietnamese);
        let menu = rig.env.vm.feature_menu();
        let stacks = &menu[1].children[0];
        assert_eq!(stacks.id, "Feature.File.Stacks");
        assert_eq!(stacks.text, title);
        assert_eq!(stacks.children.len(), 8);
    }
    assert_eq!(
        stack_texts::not_changed("en", 2),
        "2 more photos of the stack were not changed."
    );
    assert_eq!(stack_texts::not_changed("vi", 2), "Còn 2 ảnh trong stack không bị đổi.");
}

#[test]
fn a_hidden_photo_opened_by_name_opens_its_stack_when_it_is_first_in_the_folder() {
    let mut rig = Rig::unopened(&["a.jpg", "b.jpg", "c.jpg"], &[(&[1, 0], true)]);

    rig.env.open_at(&rig.folder, &rig.paths[0]);

    assert_eq!(rig.listed(), ["b.jpg", "a.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_photo_leaves_a_stack_that_has_a_member_in_another_folder() {
    let mut rig = Rig::unopened(&FOUR, &[(&[0, 1, 2, 3], false)]);
    let moved = std::path::PathBuf::from(rig.env.folder("moved")).join("a.jpg");
    std::fs::rename(&rig.paths[0], &moved).expect("move");
    let mut moves = PathKeyMap::new();
    moves.insert(rig.paths[0].clone(), moved.to_string_lossy().into_owned());
    rig.store.follow(&moves).expect("follow");
    rig.env.open(&rig.folder);
    assert_eq!(rig.current(), "b.jpg");

    rig.menu("Remove");

    assert_eq!(rig.stored(), [(vec!["c.jpg".to_owned(), "d.jpg".to_owned()], false)]);
}

#[test]
fn a_failed_delete_folds_the_stack_again_and_says_nothing_about_it() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    rig.show(1);
    rig.env.bin.fail_for(&rig.paths[1]);

    rig.recycle();

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
    assert_eq!(rig.badge(1), Some((2, 1, true)));
    assert_eq!(rig.badge(2), None);
    let status = rig.env.vm.status_text();
    assert!(!status.contains(&not_changed(1)), "{status}");
}

#[test]
fn a_batch_delete_with_a_failed_photo_folds_its_stack_again() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    rig.toggle_selected(1);
    rig.env.bin.fail_for(&rig.paths[1]);

    rig.recycle();

    assert_eq!(rig.listed(), ["b.jpg", "d.jpg"]);
    assert_eq!(rig.badge(1), Some((2, 1, true)));
}

#[test]
fn a_batch_delete_answered_with_no_says_nothing_about_the_stack() {
    let mut rig = Rig::with(&FOUR, &[(&[0, 1], true)]);
    rig.toggle_selected(2);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.recycle();

    assert_eq!(rig.listed(), ["a.jpg", "c.jpg", "d.jpg"]);
    let status = rig.env.vm.status_text();
    assert!(!status.contains(&not_changed(1)), "{status}");
}

#[test]
fn a_photo_renamed_under_a_filter_stays_known_when_its_stack_folds_it() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], false)]);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter, None);
    rig.env.settle();
    rig.show(2);
    rig.env.vm.rename_current("e");
    rig.env.settle();
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "e.jpg"]);

    rig.key(FeatureKey::StackToggle);
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg"]);
    rig.key(FeatureKey::StackToggle);

    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "e.jpg"]);
}

#[test]
fn a_sorted_folder_without_stacks_keeps_its_order_after_a_delete_and_a_rename() {
    let mut rig = Rig::unopened(&FOUR, &[]);
    let (_, others) = rig.env.images("other", &["x.jpg", "y.jpg"]);
    assert!(rig.store.group(&others, true).expect("group"));
    rig.env.open(&rig.folder);
    let sort = SortSpec {
        key: SortKey::Name,
        descending: false,
    };
    rig.env.vm.apply_library_view(Filter::default(), Some(sort));
    rig.env.settle();
    rig.show(1);
    rig.recycle();
    rig.show(3);

    rig.env.vm.rename_current("b");
    rig.env.settle();

    assert_eq!(rig.listed(), ["a.jpg", "c.jpg", "b.jpg"]);
}

#[test]
fn clearing_a_filter_that_still_waits_does_not_unfold_the_list() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    let filter = Filter {
        ratings: vec![Stars::from_value(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(filter, None);
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert_eq!(rig.listed(), ["a.jpg", "b.jpg", "d.jpg"]);
    let version = rig.env.vm.catalog().structural_version();

    rig.env.vm.clear_library_view();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);

    assert_eq!(rig.env.vm.catalog().structural_version(), version);
}

/// Everything but the file operation.
fn hold_file_action(rig: &mut Rig) {
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
}

#[test]
fn a_delete_pressed_while_another_runs_still_says_what_it_left_alone() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    rig.env.vm.recycle();
    hold_file_action(&mut rig);

    rig.env.vm.recycle();
    rig.env.settle();

    assert_eq!(rig.listed(), ["c.jpg", "d.jpg"]);
    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&not_changed(1)), "{status}");
}

#[test]
fn a_rating_pressed_while_a_delete_runs_says_what_it_left_alone() {
    let mut rig = Rig::with(&FOUR, &[(&[0, 1], true)]);
    rig.show(3);
    rig.env.vm.recycle();
    hold_file_action(&mut rig);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.show_photo(&rig.paths[0], epoch);
    hold_file_action(&mut rig);

    rig.env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&not_changed(1)), "{status}");
}

#[test]
fn a_rating_of_another_photo_does_not_report_the_stack_of_a_failing_delete() {
    let mut rig = Rig::with(&FOUR, &[(&[1, 2], true)]);
    rig.show(1);
    rig.env.bin.fail_for(&rig.paths[1]);
    rig.env.vm.recycle();
    hold_file_action(&mut rig);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.show_photo(&rig.paths[3], epoch);
    hold_file_action(&mut rig);

    rig.env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(!status.contains(&not_changed(1)), "{status}");
}

#[test]
fn a_window_close_waits_for_the_stacks_to_be_written() {
    let mut rig = Rig::with(&FOUR, &[]);
    rig.toggle_selected(1);
    rig.env.vm.apply_feature("Feature.File.Stacks.Group");

    assert!(rig.env.vm.defer_close_for_file_action());
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&closed);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    rig.env.settle();

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(rig.store.load().expect("stacks").len(), 1);
}
