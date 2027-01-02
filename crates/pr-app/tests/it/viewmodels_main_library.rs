//! Applying and clearing the filtered view of `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, L5) on files under a
//! `TempRoot`, with a fake metadata source, preload gate and sidecar writer. Rust-only, no C# counterpart. A held
//! "metadata-index" job is a scan still on its way. Also the collection members that follow file actions (L7).

use crate::support;

use std::collections::HashMap;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, Rewritten, WriteReport, WriteRequest};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::coordinators::thumbnail_loader::ThumbRequest;
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::menus::collections::CollectionAction;
use pr_app::menus::library::{self, LibraryAction};
use pr_app::viewmodels::main::{ChangeSet, WorkspaceStore};
use pr_core::abstractions::FileStat;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::kept_view::{KeptView, KeptViewStore};
use pr_core::library::meta::{ExifMeta, FlagValue, Stars, XmpMeta};
use pr_core::library::view::{FacetCounts, Filter, SortKey, SortSpec};
use pr_core::metadata::{Label, LabelNames, Rating, Replaced, XmpChange};
use pr_core::model::RawPairMode;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

const INDEX: &str = "metadata-index";

/// Stars by file name (0 when not listed), and every sidecar read.
#[derive(Default)]
struct Source {
    stars: Mutex<HashMap<String, u8>>,
    reads: Mutex<Vec<String>>,
    /// Label by file name, as the sidecar has it.
    labels: Mutex<HashMap<String, String>>,
    name_loads: Mutex<usize>,
    /// The configured name of red, when a test changed it.
    red: Mutex<Option<String>>,
    /// Camera by file name; no EXIF when not listed.
    cameras: Mutex<HashMap<String, String>>,
}

impl Source {
    fn reads(&self) -> usize {
        lock(&self.reads).len()
    }
}

impl MetadataSource for Source {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        let camera = lock(&self.cameras).get(&MainEnv::leaf(photo)).cloned()?;
        Some(ExifMeta {
            camera: Some(camera),
            ..ExifMeta::default()
        })
    }

    fn label_names(&self) -> LabelNames {
        *lock(&self.name_loads) += 1;
        let mut names = LabelNames::default();
        if let Some(red) = lock(&self.red).clone() {
            names.red = red;
        }
        names
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let name = MainEnv::leaf(photo);
        let stars = lock(&self.stars).get(&name).copied().unwrap_or(0);
        let label = lock(&self.labels).get(&name).cloned();
        lock(&self.reads).push(name);
        XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            flag: FlagValue::Unflagged,
            label,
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

#[derive(Default)]
struct Writer {
    fail: AtomicBool,
    /// Set: the write reports that it replaced zero stars, so an Undo is offered.
    replaces: AtomicBool,
    /// Set: the write also changes the photo file, from the first stat to the second.
    rewrite: Mutex<Option<(FileStat, FileStat)>>,
}

impl MetadataWriter for Writer {
    fn write(
        &self,
        _photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(MetadataFailure::Folder(io::Error::other("scripted failure")));
        }
        if self.replaces.load(Ordering::SeqCst) {
            return Ok(Replaced::Value {
                previous: XmpChange::Rating(Rating::new(0).unwrap()),
                written: change.clone(),
            });
        }
        Ok(Replaced::Nothing)
    }

    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        WriteReport {
            sidecar: Some(self.write(photo, request.change, request.expected)),
            jpeg: None,
            rewritten: lock(&self.rewrite).map(|(before, after)| Rewritten {
                path: photo.to_owned(),
                before,
                after,
            }),
        }
    }
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    writer: Arc<Writer>,
    folder: String,
}

impl Rig {
    /// A folder of `files` with the given stars, opened, rating on.
    fn with(files: &[(&str, u8)]) -> Self {
        Self::with_options(EnvOptions::default(), files)
    }

    fn with_options(options: EnvOptions, files: &[(&str, u8)]) -> Self {
        let mut env = MainEnv::with_options(options);
        let source = Arc::new(Source::default());
        lock(&source.stars).extend(files.iter().map(|(name, stars)| ((*name).to_owned(), *stars)));
        let writer = Arc::new(Writer::default());
        env.vm.set_metadata_index(source.clone(), Arc::new(IdleGate));
        env.vm.set_metadata_writer(writer.clone(), true);
        let names: Vec<&str> = files.iter().map(|(name, _)| *name).collect();
        let (folder, _) = env.images("album", &names);
        env.open(&folder);
        Self {
            env,
            source,
            writer,
            folder,
        }
    }

    /// 1.jpg and 3.jpg have five stars.
    fn new() -> Self {
        Self::with(&[("1.jpg", 5), ("2.jpg", 1), ("3.jpg", 5), ("4.jpg", 0)])
    }

    fn apply_stars(&mut self, stars: u8) {
        self.env.vm.apply_library_view(stars_filter(stars), None);
    }

    fn listed(&self) -> Vec<String> {
        let catalog = self.env.vm.catalog();
        (0..catalog.count())
            .map(|at| MainEnv::leaf(catalog.path_at(at)))
            .collect()
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    fn exists(&self, name: &str) -> bool {
        Path::new(&self.folder).join(name).exists()
    }

    fn rate(&mut self, stars: u8) {
        self.env
            .vm
            .apply_metadata(XmpChange::Rating(Rating::new(stars).unwrap()), false);
    }
}

fn stars_filter(stars: u8) -> Filter {
    Filter {
        ratings: vec![Stars::from_value(i64::from(stars))],
        ..Filter::default()
    }
}

fn dropped_text() -> String {
    feature_texts::english(FeatureText::FilterDropped)
}

#[test]
fn a_view_is_applied_when_the_index_is_ready_and_the_current_photo_stays_or_moves_on() {
    let mut rig = Rig::new();
    rig.env.vm.next(); // 2.jpg
    rig.env.settle();

    rig.apply_stars(5);
    assert!(rig.env.vm.is_library_view_pending());
    assert_eq!(rig.listed().len(), 4, "nothing is hidden before the values are read");

    rig.env.settle();
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.current(), "3.jpg", "the next match");
    assert!(!rig.env.vm.is_library_view_pending());
    assert_eq!(rig.env.vm.library_view(), Some((&stars_filter(5), None)));
}

#[test]
fn a_sort_alone_reorders_the_photos_and_keeps_the_current_one() {
    let mut rig = Rig::new();
    let sort = SortSpec {
        key: SortKey::Rating,
        descending: false,
    };
    rig.env.vm.apply_library_view(Filter::default(), Some(sort));
    rig.env.settle();

    assert_eq!(rig.listed(), ["2.jpg", "1.jpg", "3.jpg", "4.jpg"], "unrated last");
    assert_eq!(rig.current(), "1.jpg");
}

#[test]
fn a_photo_rated_out_of_the_view_stays_until_it_is_applied_again() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();

    rig.rate(2); // 1.jpg
    rig.env.settle();
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);

    rig.apply_stars(5);
    rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg"]);
}

#[test]
fn a_view_without_a_match_is_dropped_and_says_so() {
    let mut rig = Rig::new();
    rig.apply_stars(3);
    rig.env.settle();

    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_view(), None);
    assert_eq!(rig.env.vm.status_text(), dropped_text());
}

#[test]
fn a_delete_right_after_apply_recycles_the_visible_photo() {
    let mut rig = Rig::new();
    rig.env.vm.next();
    rig.env.settle();
    rig.apply_stars(5);
    rig.env.settle();

    rig.env.vm.recycle(); // 3.jpg
    rig.env.settle();

    assert!(!rig.exists("3.jpg"));
    assert!(rig.exists("2.jpg"));
    assert_eq!(rig.listed(), ["1.jpg"]);
}

#[test]
fn recycling_the_last_visible_photo_shows_all_and_discards_the_waiting_command() {
    let mut rig = Rig::with(&[("1.jpg", 1), ("2.jpg", 5), ("3.jpg", 1)]);
    rig.apply_stars(5);
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);

    rig.env.vm.run_action(1); // copy 2.jpg: the two deletes wait behind it, both pressed on the filtered view
    rig.env.vm.recycle();
    rig.env.vm.recycle();
    rig.env.settle();

    assert!(!rig.exists("2.jpg"));
    assert!(
        rig.exists("1.jpg") && rig.exists("3.jpg"),
        "the second key was discarded"
    );
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.current(), "3.jpg");
    assert_eq!(rig.env.vm.library_view(), None);
    assert_eq!(rig.env.vm.status_text(), dropped_text());
    assert!(!rig.env.vm.is_file_action_in_progress());
}

#[test]
fn undo_under_a_view_puts_the_photo_back_and_keeps_the_view() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();
    rig.env.vm.recycle(); // 1.jpg
    rig.env.settle();

    rig.env.vm.undo();
    rig.env.settle();

    assert!(rig.exists("1.jpg"));
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert!(rig.env.vm.library_view().is_some());
    rig.env.vm.clear_library_view();
    rig.env.settle();
    assert_eq!(rig.listed(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
}

#[test]
fn a_view_waits_for_the_file_action_that_runs() {
    let mut rig = Rig::new();
    rig.env.vm.run_action(0); // move 1.jpg
    rig.apply_stars(5);
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    assert!(rig.env.vm.is_library_view_pending());
    assert_eq!(
        rig.listed(),
        ["2.jpg", "3.jpg", "4.jpg"],
        "only the move took a photo off"
    );

    rig.env.settle();

    assert!(!rig.exists("1.jpg"));
    assert_eq!(rig.listed(), ["3.jpg"]);
}

#[test]
fn clearing_discards_the_waiting_command_and_reads_nothing_again() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();
    let reads = rig.source.reads();
    assert_eq!(reads, 4);

    rig.env.vm.run_action(0); // move 1.jpg
    rig.env.vm.recycle(); // waits for the move
    rig.env.vm.clear_library_view();
    rig.env.settle();

    assert!(!rig.exists("1.jpg"), "the running action goes on");
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg", "4.jpg"], "nothing was recycled");

    rig.apply_stars(5);
    rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg"]);
    assert_eq!(rig.source.reads(), reads);
}

#[test]
fn another_folder_while_indexing_drops_the_request_and_the_old_report() {
    let mut rig = Rig::new();
    let (other, _) = rig.env.images("other", &["8.jpg", "9.jpg"]);
    rig.apply_stars(5);
    assert_eq!(rig.env.runner.count_of(INDEX), 1);

    rig.env.open(&other);

    assert_eq!(rig.listed(), ["8.jpg", "9.jpg"]);
    assert_eq!(rig.env.vm.library_view(), None);
    assert!(!rig.env.vm.is_library_view_pending());
    assert_eq!(rig.source.reads(), 0, "the cancelled worker read nothing");
}

#[test]
fn a_reload_clears_the_view() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();
    let folder = rig.folder.clone();

    rig.env.open(&folder);

    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn a_failed_write_is_forgotten_and_the_sidecar_read_again() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();
    let reads = rig.source.reads();

    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.rate(2); // 1.jpg
    rig.env.settle();
    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"], "the sidecar still has five stars");
    assert_eq!(rig.source.reads(), reads + 1);
}

#[test]
fn a_rating_noted_by_this_window_follows_a_rename() {
    let mut rig = Rig::with(&[("1.cr3", 0), ("2.cr3", 0)]);
    rig.rate(5);
    rig.env.settle();
    rig.env.vm.rename_current("9");
    rig.env.settle();
    assert!(rig.exists("9.cr3"));

    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.listed(), ["9.cr3"]);
}

#[test]
fn a_renamed_photo_is_read_again_and_not_judged_by_the_old_owner_of_its_name() {
    let mut rig = Rig::with(&[("1.jpg", 5), ("2.jpg", 0)]);
    rig.apply_stars(5);
    rig.env.settle();
    rig.env.vm.clear_library_view();
    rig.env.settle();

    rig.env.vm.rename_current("9"); // 1.jpg
    rig.env.settle();
    rig.env.vm.next(); // 2.jpg
    rig.env.settle();
    rig.env.vm.rename_current("1");
    rig.env.settle();
    assert!(rig.exists("9.jpg") && rig.exists("1.jpg") && !rig.exists("2.jpg"));
    *lock(&rig.source.stars) = HashMap::from([("9.jpg".to_owned(), 5), ("1.jpg".to_owned(), 0)]);

    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.listed(), ["9.jpg"]);
}

#[test]
fn a_waiting_view_survives_the_view_before_it_running_empty() {
    let mut rig = Rig::with(&[("1.jpg", 1), ("2.jpg", 5), ("3.jpg", 1)]);
    rig.apply_stars(5);
    rig.env.settle();
    let sort = SortSpec {
        key: SortKey::Iso,
        descending: false,
    };
    rig.env.vm.apply_library_view(stars_filter(1), Some(sort)); // waits for the EXIF

    rig.env.vm.recycle(); // 2.jpg, the only photo of the applied view
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);

    assert!(!rig.exists("2.jpg"));
    assert!(rig.env.vm.is_library_view_pending());
    assert_eq!(rig.env.vm.library_view(), Some((&stars_filter(1), Some(sort))));
    assert_ne!(rig.env.vm.status_text(), dropped_text());

    rig.env.settle();
    assert!(!rig.env.vm.is_library_view_pending());
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

#[test]
fn a_folder_that_cannot_be_opened_leaves_no_photo_hidden() {
    let mut rig = Rig::new();
    rig.apply_stars(5);
    rig.env.settle();
    let missing = format!("{}-missing", rig.folder);

    rig.env.vm.open_folder(&missing, None).expect("open");
    assert_eq!(rig.listed().len(), 4, "while the scan runs");
    assert_eq!(rig.env.vm.library_view(), None);

    rig.env.settle();
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn a_label_key_reads_no_settings_on_the_ui_thread_and_the_written_text_is_read_back() {
    let mut rig = Rig::new();

    rig.env.vm.apply_metadata(XmpChange::Label(Some(Label::Red)), false); // 1.jpg
    assert_eq!(*lock(&rig.source.name_loads), 0);
    // What the writer wrote: the other program's name for red changed meanwhile.
    lock(&rig.source.labels).insert("1.jpg".to_owned(), "Rouge".to_owned());
    rig.env.settle();

    rig.env.vm.apply_library_view(
        Filter {
            labels: vec![Some("Rouge".to_owned())],
            ..Filter::default()
        },
        None,
    );
    rig.env.settle();

    assert_eq!(rig.listed(), ["1.jpg"]);
}

fn choose(rig: &mut Rig, id: &str) {
    let state = rig.env.vm.library_menu_state().expect("menu state");
    let menu = library::entries(&state);
    let action = menu.action(id).unwrap_or_else(|| panic!("no {id}"));
    rig.env.vm.apply_library_action(state.folder_epoch, action);
    rig.env.settle();
}

#[test]
fn the_menu_reads_on_request_counts_filters_sorts_and_clears() {
    let mut rig = Rig::new();
    let state = rig.env.vm.library_menu_state().expect("menu state");
    rig.env.settle();
    assert_eq!(rig.source.reads(), 0, "opening the menu reads nothing");
    assert_eq!(state.counts.xmp_pending, 4);

    choose(&mut rig, "Library.Read");
    let state = rig.env.vm.library_menu_state().unwrap();
    assert_eq!((state.counts.ratings[5], state.reading), (2, 0));
    assert_eq!(rig.listed().len(), 4, "reading hides nothing");

    // Values in the submenu: unrated, one star, five stars.
    choose(&mut rig, "Library.Rating.2");
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    let state = rig.env.vm.library_menu_state().unwrap();
    assert_eq!((state.shown, state.total), (2, 4));

    choose(&mut rig, "Library.Sort.Name");
    choose(&mut rig, "Library.Sort.Descending");
    assert_eq!(rig.listed(), ["3.jpg", "1.jpg"], "the filter stays");

    choose(&mut rig, "Library.Clear");
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn the_menu_counts_the_whole_folder_in_folder_order_under_a_sorted_filter() {
    let mut rig = Rig::new();
    lock(&rig.source.cameras).extend([
        ("1.jpg".to_owned(), "Canon R5".to_owned()),
        ("3.jpg".to_owned(), "CANON R5".to_owned()),
    ]);
    let epoch = rig.env.vm.library_menu_state().expect("menu state").folder_epoch;
    rig.env.vm.apply_library_action(epoch, &LibraryAction::Read);
    assert_eq!(rig.env.vm.library_menu_state().expect("menu state").reading, 4);
    rig.env.settle();

    let by_name_down = SortSpec {
        key: SortKey::Name,
        descending: true,
    };
    rig.env.vm.apply_library_view(stars_filter(5), Some(by_name_down));
    rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg", "1.jpg"]);

    let state = rig.env.vm.library_menu_state().expect("menu state");
    assert_eq!((state.shown, state.total, state.reading), (2, 4, 0));
    // The spelling of the first photo of the folder, not of the first one shown.
    assert_eq!(state.counts.cameras, [("Canon R5".to_owned(), 2)]);
    assert_eq!(state.counts.missing_exif, 2);
    assert_eq!(state.counts.ratings, [1, 1, 0, 0, 0, 2]);
}

#[test]
fn a_choice_of_a_menu_of_another_folder_does_nothing() {
    let mut rig = Rig::new();
    let state = rig.env.vm.library_menu_state().unwrap();
    let (other, _) = rig.env.images("other", &["8.jpg", "9.jpg"]);
    rig.env.open(&other);

    let sort = LibraryAction::Sort(Some(SortKey::Name));
    rig.env.vm.apply_library_action(state.folder_epoch, &sort);

    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn duplicate_cleanup_under_a_filter_checks_the_shown_photos_only_and_says_so() {
    let mut rig = Rig::with(&[("a.jpg", 5), ("a (1).jpg", 5), ("a (2).jpg", 0)]);
    rig.apply_stars(5);
    rig.env.settle();

    rig.env.vm.remove_duplicates(true);
    rig.env.settle();

    assert!(rig.exists("a.jpg") && !rig.exists("a (1).jpg"));
    assert!(rig.exists("a (2).jpg"), "hidden by the filter");
    let notice = feature_texts::english(FeatureText::CleanupShownOnly { shown: 2, total: 3 });
    let status = rig.env.vm.status_text();
    assert!(status.ends_with(&notice), "{status}");
}

#[test]
fn a_filter_that_hides_the_photo_changes_the_target_of_the_menu() {
    let mut rig = Rig::new();
    rig.env.vm.next(); // 2.jpg, one star
    rig.env.settle();
    let at_open = rig.env.vm.menu_file_target();
    assert!(at_open.is_some());

    rig.apply_stars(5);
    rig.env.settle();

    assert_ne!(rig.env.vm.menu_file_target(), at_open);
}

#[test]
fn duplicate_cleanup_under_a_filter_does_not_claim_a_check_that_has_not_finished() {
    let mut rig = Rig::with(&[("a.jpg", 5), ("a (1).jpg", 5), ("a (2).jpg", 0)]);
    rig.apply_stars(5);
    rig.env.settle();
    let notice = feature_texts::english(FeatureText::CleanupShownOnly { shown: 2, total: 3 });

    rig.env.vm.remove_duplicates(true);
    let running = rig.env.vm.status_text();
    assert!(!running.contains(&notice), "{running}");

    assert!(rig.env.vm.cancel_duplicate_check());
    rig.env.settle();
    let canceled = rig.env.vm.status_text();
    assert!(!canceled.contains(&notice), "{canceled}");
    assert!(rig.exists("a (1).jpg"));
}

/// Deletes (or moves) 1.jpg after this window rated it, then gives 2.jpg that name.
fn rate_remove_and_reuse_the_name(remove: fn(&mut Rig)) {
    let mut rig = Rig::with(&[("1.jpg", 0), ("2.jpg", 0)]);
    rig.apply_stars(0); // connects the index to the values of both
    rig.env.settle();
    rig.rate(5); // 1.jpg
    rig.env.settle();

    remove(&mut rig);
    rig.env.settle();
    assert!(!rig.exists("1.jpg"));
    rig.env.vm.rename_current("1");
    rig.env.settle();
    assert!(rig.exists("1.jpg") && !rig.exists("2.jpg"));

    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.env.vm.library_view(), None, "the new 1.jpg has no stars");
    assert_eq!(rig.env.vm.status_text(), dropped_text());
}

#[test]
fn a_recycled_photo_leaves_no_rating_to_the_next_owner_of_its_name() {
    rate_remove_and_reuse_the_name(|rig| {
        rig.env.vm.recycle();
    });
}

#[test]
fn a_moved_photo_leaves_no_rating_to_the_next_owner_of_its_name() {
    rate_remove_and_reuse_the_name(|rig| {
        rig.env.vm.run_action(0);
    });
}

#[test]
fn a_photo_recycled_by_the_duplicate_cleanup_leaves_no_rating_to_the_next_owner_of_its_name() {
    let mut rig = Rig::with(&[("a.jpg", 0), ("a (1).jpg", 0)]);
    let folder = Path::new(&rig.folder);
    std::fs::write(
        folder.join("a (1).jpg"),
        std::fs::read(folder.join("a.jpg")).expect("read"),
    )
    .expect("copy");
    rig.env.open(&rig.folder.clone());
    while rig.current() != "a (1).jpg" {
        rig.env.vm.next();
        rig.env.settle();
    }
    rig.rate(5);
    rig.env.settle();

    rig.env.vm.remove_duplicates(true);
    rig.env.settle();
    assert!(!rig.exists("a (1).jpg"), "the numbered copy went");
    rig.env.vm.rename_current("a (1)");
    rig.env.settle();
    assert!(rig.exists("a (1).jpg") && !rig.exists("a.jpg"));

    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.env.vm.library_view(), None);
}

#[test]
fn a_photo_that_an_undo_brings_back_has_its_values_read_again() {
    let mut rig = Rig::with(&[("1.jpg", 0), ("2.jpg", 0)]);
    rig.rate(5); // 1.jpg
    rig.env.settle();
    rig.env.vm.recycle();
    rig.env.settle();
    // The restored file says something else than what this window saved before.
    lock(&rig.source.stars).insert("1.jpg".to_owned(), 3);

    rig.env.vm.undo();
    rig.env.settle();
    rig.apply_stars(3);
    rig.env.settle();

    assert_eq!(rig.listed(), ["1.jpg"]);
}

#[test]
fn removing_a_jpeg_keeps_the_rating_that_still_waits_for_its_raw() {
    let mut rig = Rig::with(&[("1.cr3", 0), ("1.jpg", 0), ("2.jpg", 0)]);
    while rig.current() != "1.jpg" {
        rig.env.vm.next();
        rig.env.settle();
    }
    rig.env.vm.recycle();
    rig.env.vm.previous(); // 1.cr3, while the delete runs
    assert_eq!(rig.current(), "1.cr3");
    rig.rate(5); // held until the delete is over
    rig.env.settle();
    assert!(!rig.exists("1.jpg") && rig.exists("1.cr3"));

    rig.apply_stars(5);
    rig.env.settle();

    assert_eq!(rig.listed(), ["1.cr3"]);
}

/// L7: a collection of the photos of the rig, connected to the view model.
fn collect(rig: &mut Rig, names: &[&str]) -> Arc<CollectionStore> {
    let file = Path::new(&rig.folder).join("..").join("data").join("collections.json");
    let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
    let members: Vec<String> = names.iter().map(|name| path_of(rig, name)).collect();
    store.add("trip", &members).expect("add");
    rig.env.vm.set_collection_store(Arc::clone(&store));
    store
}

fn path_of(rig: &Rig, name: &str) -> String {
    Path::new(&rig.folder).join(name).to_string_lossy().into_owned()
}

/// The members, relative to the folder of the rig.
fn members(rig: &Rig, store: &CollectionStore) -> Vec<String> {
    let folder = path_of(rig, "");
    store
        .load()
        .expect("load")
        .into_iter()
        .flat_map(|collection| collection.members)
        .map(|member| {
            // TempRoot may print short names: compare the tail.
            member.get(folder.len()..).map_or_else(|| member.clone(), str::to_owned)
        })
        .collect()
}

#[test]
fn showing_a_collection_keeps_only_its_photos_together_with_the_filter() {
    let mut rig = Rig::new();
    collect(&mut rig, &["2.jpg", "3.jpg"]);
    // Read the list, as a folder open does.
    rig.env.open(&rig.folder.clone());

    rig.env.vm.show_collection(Some("TRIP".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.library_collection(), Some("TRIP"));

    rig.apply_stars(5);
    rig.env.settle();
    assert_eq!(rig.listed(), ["3.jpg"], "the filter and the collection");

    rig.env.vm.apply_library_view(Filter::default(), None);
    rig.env.settle();
    assert_eq!(
        rig.listed(),
        ["2.jpg", "3.jpg"],
        "the collection stays without a filter"
    );

    rig.env.vm.clear_library_view();
    rig.env.settle();
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_collection(), None);
}

#[test]
fn a_collection_without_a_photo_here_is_dropped_and_another_folder_forgets_it() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["2.jpg"]);
    store.create("empty").expect("create");
    rig.env.open(&rig.folder.clone());

    rig.env.vm.show_collection(Some("empty".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_collection(), None);
    assert_eq!(rig.env.vm.status_text(), dropped_text());

    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    rig.env.open(&rig.folder.clone());
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_collection(), None);
}

#[test]
fn hidden_photos_count_for_their_collections() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["2.jpg", "3.jpg"]);
    let all: Vec<String> = ["1.jpg", "2.jpg", "3.jpg", "4.jpg"]
        .iter()
        .map(|name| path_of(&rig, name))
        .collect();
    store.add("all", &all).expect("add");
    rig.env.open(&rig.folder.clone());

    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg", "3.jpg"]);

    let list = rig.env.vm.collection_list().expect("a list");
    let counts: Vec<(&str, usize)> = list
        .items
        .iter()
        .map(|item| (item.name.as_str(), item.in_folder))
        .collect();
    assert_eq!(counts, [("Quick Collection", 0), ("trip", 2), ("all", 4)]);
}

#[test]
fn deleting_the_shown_collection_shows_every_photo_again() {
    let mut rig = Rig::new();
    collect(&mut rig, &["2.jpg"]);
    rig.env.open(&rig.folder.clone());
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);

    let state = rig.env.vm.collection_menu_state().expect("menu");
    let delete = CollectionAction::Delete("trip".to_owned());
    rig.env
        .vm
        .apply_collection_action(&state.photo, state.folder_epoch, &delete);
    rig.env.settle();

    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_collection(), None);
}

#[test]
fn a_collection_member_follows_a_move_and_its_undo() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["1.jpg", "2.jpg"]);

    rig.env.vm.run_action(0); // move 1.jpg
    rig.env.settle();
    assert_eq!(members(&rig, &store), [r"Sorted\1.jpg", "2.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(members(&rig, &store), ["1.jpg", "2.jpg"]);
}

#[test]
fn a_collection_member_follows_a_rename_and_its_undo() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["1.jpg"]);

    rig.env.vm.rename_current("9");
    rig.env.settle();
    assert_eq!(members(&rig, &store), ["9.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert!(rig.exists("1.jpg"));
    assert_eq!(members(&rig, &store), ["1.jpg"]);
}

#[test]
fn a_copy_a_delete_and_their_undo_leave_the_collection_as_it_is() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["1.jpg"]);

    rig.env.vm.run_action(1); // copy
    rig.env.settle();
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(members(&rig, &store), ["1.jpg"]);

    rig.env.vm.recycle();
    rig.env.settle();
    assert!(!rig.exists("1.jpg"));
    assert_eq!(members(&rig, &store), ["1.jpg"], "a recycled member is kept");

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(members(&rig, &store), ["1.jpg"]);
}

#[test]
fn a_failed_move_changes_no_collection() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["1.jpg"]);
    let sorted = Path::new(&rig.folder).join("Sorted");
    std::fs::create_dir_all(&sorted).expect("folder");
    std::fs::write(sorted.join("1.jpg"), b"another file of this name").expect("write");

    rig.env.vm.run_action(0);
    rig.env.settle();

    assert!(rig.exists("1.jpg"), "the move was refused");
    assert_eq!(members(&rig, &store), ["1.jpg"]);
}

#[test]
fn both_files_of_a_capture_follow_its_move_and_undo() {
    let mut rig = Rig::with(&[("1.cr3", 0), ("1.jpg", 0), ("2.jpg", 0)]);
    rig.env.update_settings(|settings| {
        settings.raw_support_enabled = true;
        settings.raw_pair_mode = RawPairMode::PreferJpeg;
    });
    let folder = rig.folder.clone();
    rig.env.open(&folder);
    let store = collect(&mut rig, &["1.cr3", "1.jpg"]);
    assert_eq!(rig.env.vm.catalog().count(), 2, "one capture and one photo");

    rig.env.vm.run_action(0);
    rig.env.settle();
    assert_eq!(members(&rig, &store), [r"Sorted\1.cr3", r"Sorted\1.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(members(&rig, &store), ["1.cr3", "1.jpg"]);
}

#[test]
fn a_collection_file_that_cannot_be_read_does_not_stop_the_move() {
    let mut rig = Rig::new();
    let store = collect(&mut rig, &["1.jpg"]);
    let file = Path::new(&rig.folder).join("..").join("data").join("collections.json");
    std::fs::write(&file, b"damaged").expect("write");

    rig.env.vm.run_action(0);
    rig.env.settle();

    assert!(!rig.exists("1.jpg"), "the move went through");
    assert!(!rig.env.vm.is_file_action_in_progress());
    assert_eq!(std::fs::read(&file).expect("read"), b"damaged");
    assert!(store.load().is_err());
}

/// Moves as asked, but a file that comes back from `Sorted` under the name `changed` grows while it does: the undo then
/// fails its size check although the file is where it was.
fn changes_on_the_way_back(changed: &'static str) -> EnvOptions {
    EnvOptions {
        move_override: Some(Arc::new(move |from: &Path, to: &Path| {
            std::fs::rename(from, to)?;
            let back = from.parent().is_some_and(|folder| folder.ends_with("Sorted"));
            if back && to.file_name().is_some_and(|name| name == changed) {
                std::fs::OpenOptions::new().append(true).open(to)?.write_all(b"+")?;
            }
            Ok(())
        })),
        ..EnvOptions::default()
    }
}

#[test]
fn a_collection_member_follows_an_undo_that_fails_only_its_check() {
    let mut rig = Rig::with_options(changes_on_the_way_back("1.jpg"), &[("1.jpg", 0), ("2.jpg", 0)]);
    let store = collect(&mut rig, &["1.jpg"]);
    rig.env.vm.run_action(0);
    rig.env.settle();
    assert_eq!(members(&rig, &store), [r"Sorted\1.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();

    assert!(rig.exists("1.jpg") && !rig.exists(r"Sorted\1.jpg"), "the file is back");
    assert_eq!(members(&rig, &store), ["1.jpg"]);
}

#[test]
fn both_files_of_a_capture_follow_an_undo_that_fails_only_its_check() {
    for changed in ["1.cr3", "1.jpg"] {
        let mut rig = Rig::with_options(
            changes_on_the_way_back(changed),
            &[("1.cr3", 0), ("1.jpg", 0), ("2.jpg", 0)],
        );
        rig.env.update_settings(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        });
        let folder = rig.folder.clone();
        rig.env.open(&folder);
        let store = collect(&mut rig, &["1.cr3", "1.jpg"]);
        rig.env.vm.run_action(0);
        rig.env.settle();

        rig.env.vm.undo();
        rig.env.settle();

        // Whatever came back before the failure: every member names where its file is.
        assert!(rig.exists(changed), "{changed} is back");
        for (name, member) in ["1.cr3", "1.jpg"].into_iter().zip(members(&rig, &store)) {
            let expected = if rig.exists(name) {
                name.to_owned()
            } else {
                format!(r"Sorted\{name}")
            };
            assert_eq!(member, expected, "{changed} changed");
        }
    }
}

#[test]
fn a_reload_reads_a_rating_changed_by_another_program_after_it_was_saved() {
    let mut rig = Rig::new();
    rig.env.vm.next(); // 2.jpg
    rig.env.settle();
    rig.rate(4);
    rig.env.settle();
    lock(&rig.source.stars).insert("2.jpg".to_owned(), 3);

    rig.env.open(&rig.folder.clone());
    rig.apply_stars(3);
    rig.env.settle();

    assert_eq!(rig.listed(), ["2.jpg"]);
}

#[test]
fn a_reload_keeps_a_rating_whose_write_still_waits() {
    let mut rig = Rig::new();
    rig.env.vm.next(); // 2.jpg, one star on disk
    rig.env.settle();
    rig.rate(5);
    let folder = rig.folder.clone();

    rig.env.vm.open_folder(&folder, None).expect("open");
    rig.env
        .settle_holding("everything but the write", &["metadata-write"], |_| false);
    rig.apply_stars(5);
    rig.env
        .settle_holding("everything but the write", &["metadata-write"], |_| false);

    assert_eq!(rig.listed(), ["1.jpg", "2.jpg", "3.jpg"]);
}

/// 1.jpg and 3.jpg have one star, 2.jpg has five and is the only photo of the applied view.
fn only_one_shown() -> Rig {
    let mut rig = Rig::with(&[("1.jpg", 1), ("2.jpg", 5), ("3.jpg", 1)]);
    rig.apply_stars(5);
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);
    rig
}

#[test]
fn a_failed_delete_of_the_only_shown_photo_keeps_the_filter() {
    let mut rig = only_one_shown();
    rig.env.bin.fail_for(&path_of(&rig, "2.jpg"));

    rig.env.vm.recycle();
    rig.env.settle();

    assert!(rig.exists("2.jpg"));
    assert_eq!(rig.env.vm.library_view(), Some((&stars_filter(5), None)));
    assert_eq!(rig.listed(), ["2.jpg"]);
    assert_eq!(rig.current(), "2.jpg");
    let status = rig.env.vm.status_text();
    assert!(status.contains("locked by another process"), "{status}");
}

#[test]
fn a_failed_delete_of_the_only_shown_photo_keeps_the_collection() {
    let mut rig = Rig::new();
    collect(&mut rig, &["2.jpg"]);
    rig.env.open(&rig.folder.clone());
    rig.env.vm.show_collection(Some("trip".to_owned()));
    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg"]);
    rig.env.bin.fail_for(&path_of(&rig, "2.jpg"));

    rig.env.vm.recycle();
    rig.env.settle();

    assert_eq!(rig.env.vm.library_collection(), Some("trip"));
    assert_eq!(rig.listed(), ["2.jpg"]);
    assert_eq!(rig.current(), "2.jpg");
}

#[test]
fn a_delete_that_succeeds_on_the_only_shown_photo_still_drops_the_filter() {
    let mut rig = only_one_shown();

    rig.env.vm.recycle();
    rig.env.settle();

    assert!(!rig.exists("2.jpg"));
    assert_eq!(rig.env.vm.library_view(), None);
    assert!(!rig.env.vm.is_library_view_pending());
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

#[test]
fn a_view_chosen_while_the_failing_action_runs_is_not_replaced() {
    let mut rig = only_one_shown();
    rig.env.bin.fail_for(&path_of(&rig, "2.jpg"));

    rig.env.vm.recycle();
    rig.env
        .settle_holding("everything but the file operation", &["FileAction"], |_| false);
    rig.apply_stars(1);
    rig.env.settle();

    assert!(rig.exists("2.jpg"));
    assert_eq!(rig.env.vm.library_view(), Some((&stars_filter(1), None)));
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

/// Moves 2.jpg of 1..4 away before any view, applies `sort`, and leaves the Undo to the test.
fn moved_then_sorted(sort: SortSpec) -> Rig {
    let mut rig = Rig::new();
    rig.env.vm.next(); // 2.jpg
    rig.env.settle();
    rig.env.vm.run_action(0);
    rig.env.settle();
    rig.env.vm.apply_library_view(Filter::default(), Some(sort));
    rig.env.settle();
    rig
}

const NAME_DESCENDING: SortSpec = SortSpec {
    key: SortKey::Name,
    descending: true,
};

#[test]
fn undo_of_a_move_made_before_a_sort_goes_to_its_sorted_place() {
    let mut rig = moved_then_sorted(NAME_DESCENDING);
    assert_eq!(rig.listed(), ["4.jpg", "3.jpg", "1.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();

    assert_eq!(rig.listed(), ["4.jpg", "3.jpg", "2.jpg", "1.jpg"]);
    assert_eq!(rig.current(), "2.jpg");
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.current(), "1.jpg");

    // Once placed, another move and Undo return to the same place.
    rig.env.vm.previous();
    rig.env.settle();
    rig.env.vm.run_action(0);
    rig.env.settle();
    assert_eq!(rig.listed(), ["4.jpg", "3.jpg", "1.jpg"]);
    rig.env.vm.undo();
    rig.env.settle();
    assert_eq!(rig.listed(), ["4.jpg", "3.jpg", "2.jpg", "1.jpg"]);
}

#[test]
fn a_photo_an_undo_brings_back_is_placed_by_its_rating_once_it_is_read() {
    let sort = SortSpec {
        key: SortKey::Rating,
        descending: false,
    };
    let mut rig = moved_then_sorted(sort);
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg", "4.jpg"]);

    rig.env.vm.undo();
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert_eq!(rig.listed(), ["1.jpg", "2.jpg", "3.jpg", "4.jpg"], "not read yet");

    rig.env.settle();
    assert_eq!(rig.listed(), ["2.jpg", "1.jpg", "3.jpg", "4.jpg"]);
}

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// The workspace layout with one cell on screen, the one of 2.jpg; no thumbnail is loaded.
fn with_a_cell_on_2() -> Rig {
    let mut rig = Rig::new();
    rig.env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    rig.env.vm.set_thumbnails(Box::new(|_| None));
    rig.env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    let cell = ThumbRequest {
        path: rig.env.vm.catalog().path_at(1).to_owned(),
        stat: None,
    };
    rig.env.vm.want_thumbnails(vec![cell], Vec::new());
    rig
}

/// Runs the scan and hands its reports over one by one; returns what each changed.
fn reports(rig: &mut Rig) -> Vec<ChangeSet> {
    assert!(rig.env.runner.run_tagged(INDEX));
    let events = rig.env.inbox.drain();
    events
        .into_iter()
        .map(|event| {
            rig.env.inbox.send(event);
            rig.env.vm.pump()
        })
        .collect()
}

fn workspace_flags(changes: &[ChangeSet]) -> Vec<bool> {
    changes.iter().map(|change| change.workspace).collect()
}

#[test]
fn only_the_report_of_a_cell_on_screen_or_the_last_one_refreshes_the_workspace() {
    let mut rig = with_a_cell_on_2();
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_library_action(epoch, &LibraryAction::Read);

    assert_eq!(workspace_flags(&reports(&mut rig)), [false, true, false, true]);
}

#[test]
fn a_report_that_brings_new_label_names_refreshes_the_workspace() {
    let mut rig = with_a_cell_on_2();
    *lock(&rig.source.red) = Some("Rouge".to_owned());
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_library_action(epoch, &LibraryAction::Read);

    assert_eq!(workspace_flags(&reports(&mut rig)), [true, true, false, true]);
}

#[test]
fn the_last_report_of_a_reading_applies_the_view_and_refreshes() {
    let mut rig = with_a_cell_on_2();
    rig.apply_stars(5);

    let changes = reports(&mut rig);

    assert_eq!(workspace_flags(&changes), [false, true, false, true]);
    assert!(changes[3].catalog_changed);
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

// ---- counting once ------------------------------------------------------------------------------------------------------

/// What the filter panel counts, and the revision that makes it count again.
fn counted(rig: &Rig) -> (u64, FacetCounts) {
    (
        rig.env.vm.workspace_revisions().library,
        rig.env.vm.library_menu_state().expect("menu state").counts,
    )
}

#[test]
fn a_rating_key_counts_once_and_the_finished_write_does_not_count_again() {
    let mut rig = Rig::new();
    choose(&mut rig, "Library.Read");
    let before = counted(&rig);

    rig.rate(2); // 1.jpg
    let at_key = counted(&rig);
    rig.env.settle();

    assert_eq!(at_key.0, before.0 + 1);
    assert_eq!((at_key.1.ratings[2], at_key.1.ratings[5]), (1, 1));
    assert_eq!(counted(&rig), at_key);
}

#[test]
fn a_failed_write_a_label_write_and_an_undo_are_counted_again() {
    let mut rig = Rig::new();
    choose(&mut rig, "Library.Read");

    rig.writer.fail.store(true, Ordering::SeqCst);
    rig.rate(2);
    let at_key = counted(&rig);
    rig.env.settle();
    let failed = counted(&rig);
    assert!(failed.0 > at_key.0);
    assert_ne!(failed.1, at_key.1, "the value is not known any more");

    rig.writer.fail.store(false, Ordering::SeqCst);
    rig.env.vm.apply_metadata(XmpChange::Label(Some(Label::Red)), false);
    let at_key = counted(&rig);
    rig.env.settle();
    assert!(counted(&rig).0 > at_key.0);

    // The writes above left 1.jpg unread.
    choose(&mut rig, "Library.Read");
    rig.writer.replaces.store(true, Ordering::SeqCst);
    rig.rate(4);
    rig.env.settle();
    assert_eq!(counted(&rig).1.ratings[4], 1);
    rig.env.vm.undo();
    let at_key = counted(&rig);
    assert_eq!(at_key.1.ratings[4], 0, "the Undo noted the old value");
    rig.env.settle();
    assert!(counted(&rig).0 > at_key.0);
    assert_eq!(counted(&rig).1.ratings[4], 0);
}

#[test]
fn a_rating_whose_sidecar_a_badge_read_brought_before_the_write_ended_is_counted_again() {
    const BADGES: &str = "metadata-badges";
    let mut rig = Rig::new();
    rig.env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    rig.env.vm.set_thumbnails(Box::new(|_| None));
    rig.env.vm.set_thumbnail_delay(Arc::new(|_: Duration| {}));
    let cell = ThumbRequest {
        path: rig.env.vm.catalog().path_at(0).to_owned(),
        stat: None,
    };
    rig.env.vm.want_thumbnails(vec![cell], Vec::new());
    rig.env
        .settle_holding("everything but the badges", &[BADGES], |_| false);
    assert_eq!(rig.env.runner.count_of(BADGES), 1);

    rig.rate(2); // 1.jpg, its sidecar not read yet
    let at_key = counted(&rig);
    assert_eq!(at_key.1.ratings[2], 0);
    rig.env
        .settle_holding("everything but the write", &["metadata-write"], |_| false);
    assert_eq!(counted(&rig).0, at_key.0, "a badge report alone does not count");
    rig.env.settle();

    let written = counted(&rig);
    assert!(written.0 > at_key.0);
    assert_eq!(written.1.ratings[2], 1);
}

#[test]
fn a_hidden_photo_the_write_changed_gets_its_new_stat_without_another_count() {
    let mut rig = Rig::new();
    choose(&mut rig, "Library.Read");
    let entry = rig.env.vm.catalog().current().expect("1.jpg").clone();
    let before = FileStat {
        length: u64::try_from(entry.length.expect("length")).expect("not negative"),
        last_write_utc: entry.last_write_utc.expect("time"),
    };
    let after = FileStat {
        length: before.length + 1,
        ..before
    };
    *lock(&rig.writer.rewrite) = Some((before, after));

    rig.rate(2);
    // The view is applied while the write waits: it hides the photo.
    rig.env
        .settle_holding("everything but the write", &["metadata-write"], |_| false);
    rig.apply_stars(5);
    rig.env
        .settle_holding("everything but the write", &["metadata-write"], |_| false);
    assert_eq!(rig.listed(), ["3.jpg"]);
    let applied = counted(&rig);
    rig.env.settle();

    let hidden = rig
        .env
        .vm
        .catalog()
        .hidden_entries()
        .iter()
        .find(|hidden| MainEnv::leaf(hidden.path()) == "1.jpg")
        .expect("hidden");
    assert_eq!(hidden.length, i64::try_from(after.length).ok());
    assert_eq!(counted(&rig), applied);
}

#[test]
fn a_label_write_under_a_view_reads_the_photos_of_that_sidecar_again_shown_and_hidden() {
    let options = EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::Separate;
        }),
        ..EnvOptions::default()
    };
    let mut rig = Rig::with_options(options, &[("1.cr3", 0), ("1.jpg", 0), ("2.jpg", 0)]);
    lock(&rig.source.cameras).extend(["1.cr3", "2.jpg"].map(|name| (name.to_owned(), "A".to_owned())));
    rig.env.vm.apply_library_view(
        Filter {
            cameras: vec!["A".to_owned()],
            ..Filter::default()
        },
        Some(SortSpec {
            key: SortKey::Rating,
            descending: false,
        }),
    );
    rig.env.settle();
    assert_eq!(rig.listed(), ["1.cr3", "2.jpg"]);
    assert_eq!(rig.current(), "1.cr3");
    let reads = rig.source.reads();

    rig.env.vm.apply_metadata(XmpChange::Label(Some(Label::Red)), false);
    rig.env.settle_holding("everything but the index", &[INDEX], |_| false);
    assert_eq!(
        rig.env.vm.library_menu_state().expect("menu state").reading,
        2,
        "1.cr3 and 1.jpg"
    );
    rig.env.settle();

    let again = lock(&rig.source.reads)[reads..].to_vec();
    assert!(!again.is_empty());
    assert!(again.iter().all(|name| name.starts_with("1.")), "{again:?}");
}

#[test]
fn find_by_name_filters_and_the_title_says_so_until_cleared() {
    let mut rig = Rig::new();
    let plain = rig.env.vm.folder_title().to_owned();
    *lock(&rig.env.dialog.text_answer) = Some("3, 4".to_owned());

    choose(&mut rig, "Library.FindName");

    assert_eq!(rig.listed(), ["3.jpg", "4.jpg"]);
    let filtered = rig.env.vm.folder_title().to_owned();
    assert!(filtered.contains("2/4 shown"), "{filtered}");

    choose(&mut rig, "Library.Clear");
    assert_eq!(rig.listed().len(), 4);
    assert!(!rig.env.vm.folder_title().contains("shown"), "{plain}");
}

#[test]
fn an_empty_box_takes_the_name_filter_back() {
    let mut rig = Rig::new();
    rig.env.dialog.blank_is_cancel.store(true, Ordering::SeqCst);
    *lock(&rig.env.dialog.text_answer) = Some("3".to_owned());
    choose(&mut rig, "Library.FindName");
    assert_eq!(rig.listed(), ["3.jpg"]);

    *lock(&rig.env.dialog.text_answer) = Some(String::new());
    choose(&mut rig, "Library.FindName");

    assert_eq!(rig.listed().len(), 4);
}

#[test]
fn choosing_a_sort_leaves_the_kept_filter_that_is_not_shown() {
    let mut rig = Rig::new();
    let file = rig.env.root.join("data").join("kept-view.json");
    let store = Arc::new(KeptViewStore::new(Arc::new(PhysicalFileSystem), file));
    let mut kept = KeptView {
        on: true,
        ..KeptView::default()
    };
    kept.filter.flags = vec![FlagValue::Pick];
    store.save(&kept).expect("save");
    rig.env.vm.set_kept_view_store(Arc::clone(&store));

    choose(&mut rig, "Library.Sort.Name");
    choose(&mut rig, "Library.Sort.Descending");

    let stored = store.load().expect("load");
    assert_eq!(stored.filter.flags, [FlagValue::Pick]);
    assert_eq!(
        stored.sort,
        Some(SortSpec {
            key: SortKey::Name,
            descending: true
        })
    );
}

#[test]
fn a_kept_sort_is_asked_for_again_in_the_next_folder_only_while_the_switch_is_on() {
    let mut rig = Rig::new();
    let file = rig.env.root.join("data").join("kept-view.json");
    let store = Arc::new(KeptViewStore::new(Arc::new(PhysicalFileSystem), file));
    rig.env.vm.set_kept_view_store(Arc::clone(&store));
    let (other, _) = rig.env.images("other", &["1.jpg", "2.jpg"]);

    choose(&mut rig, "Library.Sort.Name");
    choose(&mut rig, "Library.Sort.Descending");
    rig.env.open(&other);
    assert_eq!(rig.listed(), ["1.jpg", "2.jpg"], "off by default");

    rig.env.open(&rig.folder.clone());
    choose(&mut rig, "Library.KeepView");
    choose(&mut rig, "Library.Sort.Name");
    choose(&mut rig, "Library.Sort.Descending");
    rig.env.open(&other);

    assert_eq!(rig.listed(), ["2.jpg", "1.jpg"]);
    assert!(store.load().expect("load").on);
}

#[test]
fn the_filter_menu_names_ctrl_l_while_the_key_shows_the_picks() {
    let rig = Rig::new();
    assert!(rig.env.vm.library_menu_state().expect("a menu").pick_key);
}

/// The kept view of `rig`, saved as `change` leaves it, with the switch on.
fn keep(rig: &mut Rig, change: impl FnOnce(&mut KeptView)) -> Arc<KeptViewStore> {
    let file = rig.env.root.join("data").join("kept-view.json");
    let store = Arc::new(KeptViewStore::new(Arc::new(PhysicalFileSystem), file));
    let mut kept = KeptView {
        on: true,
        ..KeptView::default()
    };
    change(&mut kept);
    store.save(&kept).expect("save");
    rig.env.vm.set_kept_view_store(Arc::clone(&store));
    store
}

const NAME_DOWN: SortSpec = SortSpec {
    key: SortKey::Name,
    descending: true,
};

#[test]
fn a_kept_filter_without_a_match_leaves_the_kept_sort() {
    let mut rig = Rig::new();
    keep(&mut rig, |kept| {
        kept.filter.ratings = stars_filter(3).ratings;
        kept.sort = Some(NAME_DOWN);
    });
    let (other, _) = rig.env.images("other", &["1.jpg", "2.jpg"]);

    rig.env.open(&other);

    assert_eq!(rig.listed(), ["2.jpg", "1.jpg"]);
    assert_eq!(rig.env.vm.library_view(), Some((&Filter::default(), Some(NAME_DOWN))));
    assert!(rig.env.vm.library_no_match());
    assert_eq!(rig.env.vm.status_text(), dropped_text());
}

#[test]
fn a_changed_condition_leaves_the_other_kept_conditions_that_are_not_shown() {
    let mut rig = Rig::new();
    let store = keep(&mut rig, |kept| kept.filter.ratings = stars_filter(5).ratings);

    choose(&mut rig, "Library.Read");
    choose(&mut rig, "Library.Flag.0");

    let stored = store.load().expect("load").filter;
    assert_eq!(stored.flags, [FlagValue::Unflagged]);
    assert_eq!(stored.ratings, stars_filter(5).ratings);
}

#[test]
fn an_open_by_name_that_never_loaded_does_not_spare_the_next_folder_the_kept_filter() {
    let mut rig = Rig::new();
    keep(&mut rig, |kept| kept.filter.ratings = stars_filter(5).ratings);
    let (other, paths) = rig.env.images("other", &["1.jpg", "2.jpg"]);
    let (third, _) = rig.env.images("third", &["1.jpg", "2.jpg"]);
    lock(&rig.source.stars).insert("2.jpg".to_owned(), 1);

    rig.env.vm.open_path(&paths[1]);
    // Superseded before its photos arrived.
    rig.env.open(&third);

    assert_eq!(rig.listed(), ["1.jpg"], "{other}");
}
