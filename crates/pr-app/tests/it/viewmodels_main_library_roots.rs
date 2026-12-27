//! The library folders of `MainViewModel`, their panel and the searches over them (view model level, no window).
//! Rust-only, no C# counterpart. Library files and photos are under a `TempRoot`; ratings are a map in memory.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::folder_load::state::ListReport;
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{CheckedMetadataSource, MetadataSource, PreloadGate};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::search_texts::{self, SearchText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::collections::CollectionAction;
use pr_app::viewmodels::main::{
    LibraryDeps, RootAction, RootsView, RuleField, SearchAction, SearchesView, SelectKind, WorkspaceStore,
};
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{LibraryStore, shard_file_name};
use pr_core::library::json_store::StoreError;
use pr_core::library::meta::{ExifMeta, Stars, XmpMeta};
use pr_core::library::query::{MatchMode, Query, RatingRule, Rule};
use pr_core::library::searches::{SavedSearch, Scope, SearchEntry, SearchStore};
use pr_core::library::view::{SortKey, SortSpec};
use pr_core::metadata::{LabelNames, Rating, Replaced, XmpChange};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_test_support::{FakeClock, RecordingLog};

use crate::support;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Stars by file name, 0 when not listed; no EXIF. A file in `failing` cannot be read.
#[derive(Default)]
struct Source {
    stars: Mutex<HashMap<String, u8>>,
    failing: Mutex<Vec<String>>,
}

impl Source {
    fn values(&self, photo: &str) -> XmpMeta {
        let stars = lock(&self.stars).get(&MainEnv::leaf(photo)).copied().unwrap_or(0);
        XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            ..XmpMeta::default()
        }
    }
}

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        self.values(photo)
    }
}

impl CheckedMetadataSource for Source {
    fn stored_label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn try_exif(&self, _photo: &str) -> io::Result<Option<ExifMeta>> {
        Ok(None)
    }

    fn try_xmp(
        &self,
        photo: &str,
        _sidecar: Option<&Path>,
        _names: &LabelNames,
        _embedded: bool,
    ) -> io::Result<XmpMeta> {
        if lock(&self.failing).contains(&MainEnv::leaf(photo)) {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        Ok(self.values(photo))
    }
}

/// Always idle. A folder put into `vanish` is removed by the first wait after the index of the folder before it is
/// written, which is when a scan has listed it and not yet walked it.
#[derive(Default)]
struct IdleGate {
    vanish: Mutex<Option<Vanish>>,
}

struct Vanish {
    store: Arc<LibraryStore>,
    parent: String,
    folder: PathBuf,
}

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        if let Some(vanish) = lock(&self.vanish).as_ref()
            && vanish.folder.exists()
            && vanish.store.read_shard(&vanish.parent).expect("read").is_some()
        {
            std::fs::remove_dir_all(&vanish.folder).expect("remove");
        }
        true
    }
}

fn stars(value: u8) -> Stars {
    Stars::from_value(i64::from(value))
}

fn library_search(name: &str, rule: Rule) -> SavedSearch {
    SavedSearch {
        name: name.to_owned(),
        scope: Scope::Library,
        query: Query {
            match_mode: MatchMode::All,
            rules: vec![rule],
        },
        sort: None,
    }
}

fn best() -> SavedSearch {
    library_search("Best", Rule::Rating(RatingRule::AtLeast(stars(5))))
}

struct Rig {
    env: MainEnv,
    source: Arc<Source>,
    store: Arc<LibraryStore>,
    searches: Arc<SearchStore>,
    collections: Arc<CollectionStore>,
    scan_gate: Arc<IdleGate>,
    album: String,
}

impl Rig {
    /// The folder `album` with 1.jpg, 2.jpg and 3.jpg is open; 1 and 3 have five stars. The library is connected and
    /// empty. The layout is the workspace.
    fn new(saved: &[SavedSearch]) -> Self {
        let mut rig = Self::unopened(saved);
        rig.env.open(&rig.album);
        rig
    }

    /// The same before any folder is opened.
    fn unopened(saved: &[SavedSearch]) -> Self {
        let mut env = MainEnv::new();
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let source = Arc::new(Source::default());
        lock(&source.stars).extend([("1.jpg", 5), ("2.jpg", 1), ("3.jpg", 5)].map(|(n, s)| (n.to_owned(), s)));
        let data = env.root.join("data");
        let file_system = Arc::new(PhysicalFileSystem);
        let store = Arc::new(LibraryStore::new(
            file_system.clone(),
            Arc::new(RecordingLog::new()),
            data.join("library.json"),
            data.join("library-index"),
        ));
        let searches = Arc::new(SearchStore::new(file_system.clone(), data.join("searches.json")));
        for search in saved {
            searches.save_as(search, None).expect("save");
        }
        let collections = Arc::new(CollectionStore::new(file_system.clone(), data.join("collections.json")));
        env.vm.set_metadata_index(source.clone(), Arc::new(IdleGate::default()));
        let scan_gate = Arc::new(IdleGate::default());
        env.vm.set_collection_store(collections.clone());
        env.vm.set_search_store(searches.clone());
        let scan_runner = env.runner.clone();
        env.vm.set_library(LibraryDeps {
            file_system: file_system.clone(),
            source: source.clone(),
            gate: scan_gate.clone(),
            store: store.clone(),
            edits: Arc::new(EditStore::new(file_system, data.join("edits.json"))),
            collections: collections.clone(),
            searches: searches.clone(),
            clock: Arc::new(FakeClock::new()),
            scan_runner,
        });
        let (album, _) = env.images("album", &["1.jpg", "2.jpg", "3.jpg"]);
        Self {
            env,
            source,
            store,
            searches,
            collections,
            scan_gate,
            album,
        }
    }

    fn refresh(&mut self) {
        self.env.settle();
        self.env.vm.want_panels(&[PanelKind::Searches, PanelKind::LibraryRoots]);
        self.env.settle();
    }

    fn root(&mut self, action: RootAction) {
        self.env.vm.apply_root_action(&action);
        self.env.settle();
    }

    /// Adds `folder` to the library and scans it.
    fn index(&mut self, folder: &str) {
        self.root(RootAction::Add(folder.to_owned()));
        self.root(RootAction::Update(folder.to_owned()));
    }

    fn roots(&self) -> RootsView {
        self.env.vm.library_roots_view().expect("panel")
    }

    fn view(&self) -> SearchesView {
        self.env.vm.saved_searches_view().expect("panel")
    }

    fn search(&mut self, action: SearchAction) {
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.apply_search_action(epoch, &action);
        self.refresh();
    }

    fn show(&mut self, name: &str) {
        self.search(SearchAction::Show(Some(name.to_owned())));
    }

    fn built(&self, kind: PanelKind, language: &str) -> Built {
        let snapshot = panels::read(kind, &self.env.vm, &ShellSnapshot::default());
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(kind.owner(), area, language);
        panels::build(&snapshot, &mut builder);
        builder.finish(false)
    }

    /// A click on the item of the library folders panel that shows `text`.
    fn click_folders(&mut self, text: &str) {
        let built = self.built(PanelKind::LibraryRoots, "en");
        let index = built
            .items
            .iter()
            .find(|item| matches!(&item.kind, ItemKind::Button { text: shown, .. } if shown == text))
            .unwrap_or_else(|| panic!("no button {text}"))
            .id
            .index;
        let snapshot = panels::read(PanelKind::LibraryRoots, &self.env.vm, &ShellSnapshot::default());
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::LibraryRoots.owner(),
                index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&outcome, None, &snapshot).expect("the button does something");
        panels::apply(&mut self.env.vm, &action);
        self.env.settle();
    }
}

fn texts_of(built: &Built) -> Vec<String> {
    built
        .items
        .iter()
        .filter_map(|item| match &item.kind {
            ItemKind::Header { text, .. }
            | ItemKind::Label { text }
            | ItemKind::Button { text, .. }
            | ItemKind::Check { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn without_a_library_file_nothing_is_read_and_no_worker_starts() {
    let mut rig = Rig::new(&[]);

    rig.env.vm.want_panels(&[PanelKind::Searches, PanelKind::LibraryRoots]);

    for worker in ["library", "library-probe", "library-scan", "library-query"] {
        assert_eq!(rig.env.runner.count_of(worker), 0, "{worker}");
    }
    assert!(!rig.env.root.join("data").join("library.json").exists());
    assert!(rig.roots().rows.is_empty());
    assert_eq!(rig.roots().addable, Some(rig.album.clone()));
}

#[test]
fn the_open_folder_is_added_updated_and_dated() {
    let mut rig = Rig::new(&[]);
    rig.refresh();

    rig.click_folders("Add this folder");

    let row = rig.roots().rows.remove(0);
    assert_eq!((row.path.clone(), row.updated), (rig.album.clone(), None));
    assert_eq!(rig.roots().addable, None, "it is a library folder now");
    let first = search_texts::text("en", SearchText::FirstScan);
    assert!(texts_of(&rig.built(PanelKind::LibraryRoots, "en")).contains(&first));

    rig.click_folders("Update");

    let view = rig.roots();
    assert_eq!(view.rows[0].updated.as_deref(), Some("2026-01-01"));
    assert_eq!(view.progress, None);
    assert_eq!(view.last.map(|last| (last.read, last.failed)), Some((3, 0)));
    let shard = rig.store.read_shard(&rig.album).expect("read").expect("indexed");
    assert_eq!(shard.photos.len(), 3);
    assert!(!texts_of(&rig.built(PanelKind::LibraryRoots, "en")).contains(&first));
}

#[test]
fn removing_a_folder_keeps_the_indexes_another_folder_holds() {
    let mut rig = Rig::new(&[]);
    let sub = Path::new(&rig.album).join("sub");
    std::fs::create_dir_all(&sub).expect("subfolder");
    std::fs::write(sub.join("4.jpg"), [0xFF, 0xD8, 0xFF, 0xD9]).expect("photo");
    let sub = sub.to_string_lossy().into_owned();
    let album = rig.album.clone();
    rig.index(&album);
    rig.root(RootAction::Add(sub.clone()));
    let indexed = |rig: &Rig, folder: &str| rig.store.read_shard(folder).expect("read").is_some();

    rig.root(RootAction::Remove(sub.clone()));
    assert!(indexed(&rig, &sub), "the album holds it");

    rig.root(RootAction::Add(sub.clone()));
    rig.root(RootAction::Remove(album.clone()));
    assert!(!indexed(&rig, &album));
    assert!(indexed(&rig, &sub), "the other folder holds it");
    assert_eq!(rig.store.roots().expect("roots"), [sub]);
    assert!(Path::new(&album).join("1.jpg").exists(), "no photo is deleted");
}

#[test]
fn a_refused_confirmation_removes_nothing() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.root(RootAction::Remove(album.clone()));

    assert_eq!(rig.store.roots().expect("roots"), [album]);
}

#[test]
fn a_stopped_update_gets_no_date() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    rig.root(RootAction::Add(album.clone()));

    rig.env.vm.apply_root_action(&RootAction::Update(album));
    assert_eq!(rig.roots().progress, Some((0, 0)));
    rig.env.vm.apply_root_action(&RootAction::Stop);
    rig.env.settle();

    let view = rig.roots();
    assert_eq!(view.progress, None);
    assert!(view.last.is_some_and(|last| last.canceled));
    assert_eq!(view.rows[0].updated, None);
}

#[test]
fn a_window_close_stops_the_scan_and_waits_for_it_to_end() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    rig.root(RootAction::Add(album.clone()));
    rig.env.vm.apply_root_action(&RootAction::Update(album));
    assert_eq!(rig.env.runner.count_of("library-scan"), 1);

    assert!(rig.env.vm.defer_close_for_file_action());
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    assert!(
        !rig.env
            .vm
            .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)))
    );
    assert!(!ran.load(Ordering::SeqCst));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    assert!(rig.roots().last.is_some_and(|last| last.canceled));
}

#[test]
fn a_filter_over_the_library_shows_its_list_and_a_second_click_goes_back() {
    let mut rig = Rig::new(&[best()]);
    lock(&rig.source.failing).push("2.jpg".to_owned());
    let album = rig.album.clone();
    rig.index(&album);
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.refresh();

    rig.show("Best");

    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.found_search_name(), Some("Best"));
    let view = rig.view();
    assert!(view.rows[0].shown && view.rows[0].runnable);
    let found = view.found.expect("result");
    assert_eq!(found.view.updated.as_deref(), Some("2026-01-01"));
    assert_eq!((found.view.not_read, found.view.missing, found.view.offline), (1, 0, 0));
    assert_eq!(found.changed, 0);
    let run_again = workspace_texts::text_for("en", WorkspaceText::RunAgain);
    assert!(texts_of(&rig.built(PanelKind::Searches, "en")).contains(&run_again));

    rig.search(SearchAction::Show(None));

    assert_eq!(rig.env.names(), ["9.jpg"]);
    assert_eq!(rig.env.vm.found_search_name(), None);
}

#[test]
fn a_photo_that_stops_matching_stays_until_the_search_runs_again() {
    let trip = library_search("Trip photos", Rule::Collection("Trip".to_owned()));
    let mut rig = Rig::new(&[trip]);
    let album = rig.album.clone();
    let members = ["1.jpg", "3.jpg"].map(|name| Path::new(&album).join(name).to_string_lossy().into_owned());
    rig.collections.add("Trip", &members).expect("collection");
    rig.index(&album);
    rig.refresh();
    rig.show("Trip photos");
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);

    let state = rig.env.vm.collection_menu_state().expect("menu");
    rig.env.vm.apply_collection_action(
        &state.photo,
        state.folder_epoch,
        &CollectionAction::Toggle("Trip".to_owned()),
    );
    rig.refresh();

    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.view().found.map(|found| found.changed), Some(1));

    rig.search(SearchAction::RunAgain);

    assert_eq!(rig.env.names(), ["3.jpg"]);
    assert_eq!(rig.view().found.map(|found| found.changed), Some(0));
}

#[test]
fn a_search_without_a_match_keeps_the_view() {
    let nothing = library_search("Nothing", Rule::NameContains("zzz".to_owned()));
    let mut rig = Rig::new(&[nothing]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    rig.show("Nothing");

    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.found_search_name(), None);
    let none = SearchText::NoneFound {
        not_read: 0,
        missing: 0,
        offline: 0,
    };
    assert_eq!(rig.env.vm.status_text(), search_texts::text("en", none));
}

#[test]
fn a_filter_takes_only_folders_of_the_library() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    rig.root(RootAction::Add(album.clone()));
    rig.refresh();
    let outside = rig.env.folder("elsewhere");
    rig.search(SearchAction::New);
    rig.search(SearchAction::Add(RuleField::Rating));
    let scope = |rig: &Rig| rig.view().draft.and_then(|draft| draft.scope);
    assert_eq!(scope(&rig), Some(Scope::View));
    rig.search(SearchAction::CycleScope);
    assert_eq!(scope(&rig), Some(Scope::Library));

    *lock(&rig.env.dialog.picked) = Some(PathBuf::from(outside));
    rig.search(SearchAction::CycleScope);
    assert_eq!(
        scope(&rig),
        Some(Scope::View),
        "a folder outside the library is refused"
    );
    assert_eq!(
        rig.env.vm.status_text(),
        search_texts::text("en", SearchText::OutsideLibrary)
    );

    *lock(&rig.env.dialog.picked) = Some(PathBuf::from(&album));
    rig.search(SearchAction::CycleScope);
    rig.search(SearchAction::CycleScope);
    assert_eq!(scope(&rig), Some(Scope::Folders(vec![album.clone()])));

    *lock(&rig.env.dialog.text_answer) = Some("Mine".to_owned());
    rig.search(SearchAction::SaveDraft);

    let stored = rig.searches.load().expect("load");
    let [SearchEntry::Ready(search)] = stored.as_slice() else {
        panic!("one filter: {stored:?}");
    };
    assert_eq!(search.scope, Scope::Folders(vec![album]));
}

#[test]
fn counts_are_grouped_and_every_text_is_in_both_languages() {
    assert_eq!(search_texts::progress("en", 1_200, 9_800), "1,200 / 9,800");
    assert_eq!(search_texts::progress("vi", 1_200, 9_800), "1.200 / 9.800");
    assert_eq!(search_texts::grouped("en", 100), "100");
    assert_eq!(search_texts::grouped("en", 1_000), "1,000");
    assert_eq!(search_texts::grouped("en", 1_234_567), "1,234,567");

    for sentence in [
        SearchText::LibraryTitle,
        SearchText::AddFolder,
        SearchText::UpdateFolder,
        SearchText::StopScan,
        SearchText::RemoveFolder,
        SearchText::FindFolder,
        SearchText::Updated { day: "2026-01-01" },
        SearchText::NeverUpdated,
        SearchText::FirstScan,
        SearchText::NeedsUpdate,
        SearchText::RootOffline,
        SearchText::RootGone,
        SearchText::RemoveRootQuestion { folder: "x" },
        SearchText::FindRefused { found: 15, sampled: 20 },
        SearchText::Changed { count: 2 },
        SearchText::Narrow,
        SearchText::ScopeLibrary,
        SearchText::Undecided { count: 1 },
        SearchText::NotInLibrary { folder: "x" },
        SearchText::NotAllUpdated,
        SearchText::NoRoots,
        SearchText::OutsideLibrary,
        SearchText::Searching,
        SearchText::SearchDone,
    ] {
        let english = search_texts::text("en", sentence);
        let vietnamese = search_texts::text("vi", sentence);
        assert_ne!(english, vietnamese, "{sentence:?}");
        for text in [english, vietnamese] {
            assert!(!text.is_empty() && !text.contains("Lightroom") && !text.contains("Adobe"));
        }
    }
}

#[test]
fn an_update_that_could_not_walk_every_folder_gets_no_date() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    let sub = Path::new(&album).join("sub");
    std::fs::create_dir_all(&sub).expect("subfolder");
    *lock(&rig.scan_gate.vanish) = Some(Vanish {
        store: rig.store.clone(),
        parent: album.clone(),
        folder: sub,
    });

    rig.index(&album);

    let view = rig.roots();
    assert_eq!(
        view.last.map(|last| (last.folders, last.unreadable_folders)),
        Some((1, 1))
    );
    assert_eq!(view.rows[0].updated, None);
}

fn none_found() -> String {
    let none = SearchText::NoneFound {
        not_read: 0,
        missing: 0,
        offline: 0,
    };
    search_texts::text("en", none)
}

#[test]
fn an_empty_result_says_that_an_index_was_not_searched() {
    let nothing = library_search("Nothing", Rule::NameContains("zzz".to_owned()));
    let mut rig = Rig::new(&[nothing]);
    let album = rig.album.clone();
    rig.index(&album);
    let index = rig.env.root.join("data").join("library-index");
    std::fs::write(index.join("newer.json"), r#"{"version":99}"#).expect("index");
    rig.refresh();

    rig.show("Nothing");

    let unsearched = search_texts::text("en", SearchText::Unsearched { count: 1 });
    assert_eq!(rig.env.vm.status_text(), format!("{} {unsearched}.", none_found()));
}

#[test]
fn a_search_says_which_folders_it_could_not_look_at() {
    let mut rig = Rig::new(&[best()]);
    rig.refresh();

    rig.show("Best");

    assert_eq!(rig.env.vm.status_text(), search_texts::text("en", SearchText::NoRoots));
    let album = rig.album.clone();
    rig.root(RootAction::Add(album));

    rig.show("Best");

    let never = search_texts::text("en", SearchText::NotAllUpdated);
    assert_eq!(rig.env.vm.status_text(), format!("{} {never}.", none_found()));
}

#[test]
fn a_folder_removed_from_the_library_is_named_under_the_result() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    let mut both = best();
    both.scope = Scope::Folders(vec![album.clone(), other.clone()]);
    rig.searches.save_as(&both, None).expect("save");
    rig.index(&album);
    rig.index(&other);
    rig.root(RootAction::Remove(other.clone()));
    rig.refresh();

    rig.show("Best");

    let found = rig.view().found.expect("result");
    assert_eq!(found.view.left_out, std::slice::from_ref(&other));
    let note = search_texts::text("en", SearchText::NotInLibrary { folder: &other });
    assert!(texts_of(&rig.built(PanelKind::Searches, "en")).contains(&note));
}

#[test]
fn a_result_list_is_named_and_no_file_of_it_is_touched() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    // Something to undo from before the list.
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.bin.recycled().len(), 1);
    rig.index(&album);
    rig.refresh();
    rig.show("Best");
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
    assert!(
        rig.env.vm.folder_title().contains("Best"),
        "{}",
        rig.env.vm.folder_title()
    );
    assert!(
        rig.env.vm.folder_text().contains("Best"),
        "{}",
        rig.env.vm.folder_text()
    );
    // Every later title refresh keeps the name: the list has no session folder to take it from.
    rig.env.vm.next();
    rig.env.settle();
    rig.env.vm.refresh_localized_text();
    assert!(
        rig.env.vm.folder_title().contains("Best"),
        "{}",
        rig.env.vm.folder_title()
    );
    let refused = workspace_texts::text_for("en", WorkspaceText::NotInList);

    rig.env.vm.remove_duplicates(false);
    rig.env.settle();
    assert_eq!(rig.env.vm.status_text(), refused);

    assert_eq!(rig.env.bin.recycled().len(), 1);
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
    for name in ["1.jpg", "3.jpg"] {
        assert!(Path::new(&album).join(name).exists(), "{name}");
    }
}

#[test]
fn a_result_list_takes_the_order_of_its_filter() {
    let mut sorted = best();
    sorted.sort = Some(SortSpec {
        key: SortKey::Name,
        descending: true,
    });
    let mut rig = Rig::new(&[sorted]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    rig.show("Best");

    assert_eq!(rig.env.names(), ["3.jpg", "1.jpg"]);
    // The order comes after the photos and does not take their status line away.
    assert_eq!(rig.env.vm.status_text(), shown_two());
}

fn shown_two() -> String {
    workspace_texts::list_loaded("en", 2, &ListReport::default())
}

#[test]
fn a_search_result_is_a_list_that_runs_again_and_leads_back() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.refresh();
    rig.env.preload.clear_events();

    rig.show("Best");

    assert!(rig.env.vm.is_list_view());
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Best"));
    assert_eq!(rig.env.vm.shown_folder(), None);
    assert!(rig.env.vm.session().is_none());
    assert_eq!(rig.env.vm.status_text(), shown_two());
    assert_eq!(rig.env.preload.count_of("window:true"), 1);

    rig.env.vm.remove_duplicates(false);
    rig.env.settle();
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::NotInList)
    );
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);

    // Only the search can find a photo that is new in the index.
    rig.env.add_image(&album, "4.jpg");
    lock(&rig.source.stars).insert("4.jpg".to_owned(), 5);
    rig.root(RootAction::Update(album));
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);

    rig.search(SearchAction::RunAgain);

    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg", "4.jpg"]);
    assert_eq!(rig.env.vm.current_index(), 1, "the photo on screen stays");
    let back = workspace_texts::text_for("en", WorkspaceText::BackToFolder);
    assert!(texts_of(&rig.built(PanelKind::Searches, "en")).contains(&back));
    assert!(!texts_of(&rig.built(PanelKind::Collections, "en")).contains(&back));

    rig.search(SearchAction::LeaveList);

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["9.jpg"]);
    assert!(rig.view().found.is_none());
    assert_eq!(rig.env.preload.count_of("window:false"), 1);
}

#[test]
fn a_collection_opened_after_a_search_result_takes_its_place() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    let member = Path::new(&album).join("2.jpg").to_string_lossy().into_owned();
    rig.collections.add("Trip", &[member]).expect("collection");
    rig.index(&album);
    rig.refresh();
    rig.show("Best");
    assert_eq!(rig.env.vm.found_search_name(), Some("Best"));

    rig.env.vm.open_collection_everywhere("Trip");
    rig.env.settle();

    assert_eq!(rig.env.names(), ["2.jpg"]);
    assert_eq!(rig.env.vm.list_title().as_deref(), Some("Trip"));
    assert_eq!(rig.env.vm.found_search_name(), None);
    let view = rig.view();
    assert!(view.found.is_none() && !view.rows[0].shown);
    let back = workspace_texts::text_for("en", WorkspaceText::BackToFolder);
    assert!(texts_of(&rig.built(PanelKind::Collections, "en")).contains(&back));

    rig.env.vm.run_list_again();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["2.jpg"]);

    rig.env.vm.leave_list_view();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
}

#[test]
fn classic_shows_no_search_result() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.refresh();

    // The search still runs when the layout changes.
    ask_best(&mut rig);
    rig.env.vm.switch_layout();
    rig.env.settle();
    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["9.jpg"]);

    rig.env.vm.switch_layout();
    rig.refresh();
    rig.show("Best");
    assert!(rig.env.vm.is_list_view());
    rig.env.vm.switch_layout();
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.vm.shown_folder().map(MainEnv::leaf).as_deref(), Some("album"));
}

#[test]
fn a_search_result_does_not_replace_the_folder_of_a_running_file_action() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    ask_best(&mut rig);
    rig.env.vm.recycle();
    rig.env.settle_holding("the search", &["FileAction"], |_| false);
    assert!(rig.env.vm.is_file_action_in_progress());
    assert!(!rig.env.vm.is_list_view());
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["2.jpg", "3.jpg"]);
    assert_eq!(rig.env.bin.recycled().len(), 1);
}

/// Asks for the library filter `Best` and leaves its search queued.
fn ask_best(rig: &mut Rig) {
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env
        .vm
        .apply_search_action(epoch, &SearchAction::Show(Some("Best".to_owned())));
    assert_eq!(rig.env.runner.count_of("library-query"), 1);
    assert_eq!(
        rig.env.vm.status_text(),
        search_texts::text("en", SearchText::Searching)
    );
}

/// The album is still on screen, on `current`, and the status says that the search finished.
fn assert_result_held_back(rig: &Rig, current: &str) {
    assert_eq!(rig.env.vm.found_search_name(), None);
    assert_eq!(rig.env.vm.list_title(), None);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
    let shown = rig.env.vm.catalog().current().map(|entry| MainEnv::leaf(entry.path()));
    assert_eq!(shown.as_deref(), Some(current));
    assert_eq!(
        rig.env.vm.status_text(),
        search_texts::text("en", SearchText::SearchDone)
    );
}

/// The indexed album with the library filter `Best` asked for and its search still queued.
fn searching_album(mut rig: Rig) -> Rig {
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();
    ask_best(&mut rig);
    rig
}

#[test]
fn a_search_result_opens_when_the_user_did_nothing() {
    let mut rig = searching_album(Rig::new(&[best()]));

    rig.env.settle();

    assert_eq!(rig.env.vm.found_search_name(), Some("Best"));
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);
}

#[test]
fn a_search_result_does_not_replace_the_view_on_another_photo() {
    let mut rig = searching_album(Rig::new(&[best()]));

    rig.env.vm.next();
    rig.env.settle();

    assert_result_held_back(&rig, "2.jpg");
}

#[test]
fn a_held_back_search_result_leaves_a_later_failure_on_the_status_line() {
    let mut rig = searching_album(Rig::new(&[best()]));
    rig.env.vm.next();
    rig.env
        .settle_holding("the next photo to be presented", &["library-query"], |_| false);
    rig.env.vm.set_failure_status("A rating was not saved.");

    rig.env.settle();

    assert_eq!(
        rig.env.vm.status_text(),
        format!(
            "A rating was not saved.\n{}",
            search_texts::text("en", SearchText::SearchDone)
        )
    );
    assert!(rig.env.vm.status_needs_attention());
}

#[test]
fn a_search_result_does_not_replace_the_view_after_a_rating() {
    let mut rig = Rig::new(&[best()]);
    rig.env.vm.set_metadata_writer(Arc::new(Writes), true);
    rig.env.settle();
    let mut rig = searching_album(rig);

    let four = XmpChange::Rating(Rating::new(4).expect("stars"));
    rig.env.vm.apply_metadata(four, false);
    rig.env.settle();

    assert_result_held_back(&rig, "1.jpg");
}

/// Every photo opens with a default recipe.
struct PlainEdits;

impl EditSource for PlainEdits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

#[test]
fn a_search_result_does_not_close_develop() {
    let mut rig = Rig::unopened(&[best()]);
    rig.env
        .vm
        .set_develop(Arc::new(PlainEdits), Arc::new(render_platform_image));
    rig.env.open(&rig.album);
    let mut rig = searching_album(rig);

    rig.env.vm.toggle_edit_mode();
    assert!(rig.env.vm.is_edit_mode());
    rig.env
        .settle_holding("the edit on screen", &["library-query"], |_| false);
    rig.env.settle();

    assert!(rig.env.vm.is_edit_mode());
    assert_result_held_back(&rig, "1.jpg");
}

#[test]
fn a_search_still_running_does_not_replace_what_was_asked_for_later() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    ask_best(&mut rig);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_search_action(epoch, &SearchAction::Show(None));
    assert_ne!(
        rig.env.vm.status_text(),
        search_texts::text("en", SearchText::Searching),
        "a canceled search no longer says that it runs"
    );
    rig.env.settle();

    assert_eq!(rig.env.vm.found_search_name(), None);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
}

#[test]
fn the_search_of_a_deleted_filter_shows_nothing() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    ask_best(&mut rig);
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env
        .vm
        .apply_search_action(epoch, &SearchAction::Delete("Best".to_owned()));
    rig.env
        .settle_holding("the filter to be deleted", &["library-query"], |_| false);
    rig.env.settle();

    assert_eq!(rig.env.vm.found_search_name(), None);
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
}

#[test]
fn a_result_whose_files_are_gone_still_says_what_was_not_searched() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    let index = rig.env.root.join("data").join("library-index");
    std::fs::write(index.join("newer.json"), r#"{"version":99}"#).expect("index");
    rig.refresh();

    ask_best(&mut rig);
    hold_list_scan(&mut rig);
    for name in ["1.jpg", "3.jpg"] {
        std::fs::remove_file(Path::new(&album).join(name)).expect("remove");
    }
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    let status = rig.env.vm.status_text();
    let empty = workspace_texts::list_empty("en", "Best", &ListReport::default());
    let unsearched = search_texts::text("en", SearchText::Unsearched { count: 1 });
    assert!(status.starts_with(&empty), "{status}");
    assert!(status.ends_with(&format!(". {unsearched}.")), "{status}");
}

/// Runs the queued search and leaves the scan of its list queued.
fn hold_list_scan(rig: &mut Rig) {
    rig.env
        .settle_holding("the search result", &["Scan"], |env| env.runner.count_of("Scan") == 1);
    assert_eq!(rig.env.runner.count_of("Scan"), 1);
}

/// Opens the editor of `Best`, changes it by `change` and saves it while its search is still queued.
fn save_while_searching(rig: &mut Rig, change: SearchAction) {
    ask_best(rig);
    let epoch = rig.env.vm.folder_load_epoch();
    for action in [SearchAction::Edit("Best".to_owned()), change, SearchAction::SaveDraft] {
        rig.env.vm.apply_search_action(epoch, &action);
    }
    rig.env
        .settle_holding("the filter to be saved", &["library-query"], |_| false);
}

#[test]
fn a_filter_saved_while_its_search_runs_is_searched_as_saved() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();
    *lock(&rig.env.dialog.text_answer) = Some("1".to_owned());

    save_while_searching(&mut rig, SearchAction::ChangeValue(0));

    assert_eq!(rig.env.runner.count_of("library-query"), 2);
    rig.env.settle();
    assert_eq!(rig.env.vm.found_search_name(), Some("Best"));
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
}

#[test]
fn a_filter_moved_to_the_open_folder_while_its_search_runs_shows_no_list() {
    let mut rig = Rig::new(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    let (other, _) = rig.env.images("other", &["8.jpg", "9.jpg"]);
    lock(&rig.source.stars).insert("9.jpg".to_owned(), 5);
    rig.env.open(&other);
    rig.refresh();

    save_while_searching(&mut rig, SearchAction::CycleScope);
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["9.jpg"]);
}

#[test]
fn classic_gives_up_a_result_still_read_when_no_folder_was_open() {
    let mut rig = Rig::unopened(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();

    ask_best(&mut rig);
    hold_list_scan(&mut rig);
    rig.env.vm.switch_layout();
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert!(rig.env.names().is_empty());
}

#[test]
fn back_from_a_result_with_no_folder_open_goes_to_the_folder_of_the_photo() {
    let mut rig = Rig::unopened(&[best()]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();
    rig.show("Best");
    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.env.names(), ["1.jpg", "3.jpg"]);

    rig.search(SearchAction::LeaveList);

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.current_index(), 2, "the photo on screen stays");
}

#[test]
fn an_undo_after_the_search_ran_again_opens_the_folder_of_the_restored_photos() {
    let mut rig = Rig::new(&[best()]);
    lock(&rig.source.stars).insert("2.jpg".to_owned(), 5);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();
    rig.show("Best");
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
    let epoch = rig.env.vm.folder_load_epoch();
    let third = rig.env.vm.catalog().path_at(2).to_owned();
    rig.env.vm.select_photo(&third, epoch, SelectKind::Toggle);
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 2);
    rig.env.vm.recycle();
    rig.env.settle();
    assert_eq!(rig.env.bin.recycled().len(), 2);
    rig.search(SearchAction::RunAgain);
    assert_eq!(rig.env.names(), ["2.jpg"]);

    rig.env.vm.undo();
    rig.env.settle();

    assert!(!rig.env.vm.is_list_view());
    assert_eq!(rig.env.names(), ["1.jpg", "2.jpg", "3.jpg"]);
}

/// Writes nothing and reports every change as written.
struct Writes;

impl MetadataWriter for Writes {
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

/// Name and stars of the indexed photos of `folder`.
fn indexed(rig: &Rig, folder: &str) -> Vec<(String, u8)> {
    let shard = rig.store.read_shard(folder).expect("read").expect("indexed");
    shard
        .photos
        .iter()
        .map(|record| {
            let stars = record.meta().xmp.ready().expect("read").rating.value();
            (record.name().to_owned(), stars)
        })
        .collect()
}

#[test]
fn a_rating_and_a_move_reach_the_index_of_a_library_folder() {
    let mut rig = Rig::new(&[]);
    // As the shell does it: the writer after the library.
    rig.env.vm.set_metadata_writer(Arc::new(Writes), true);
    rig.env.settle();
    let album = rig.album.clone();
    let sorted = Path::new(&album).join("sorted");
    std::fs::create_dir_all(&sorted).expect("subfolder");
    let sorted = sorted.to_string_lossy().into_owned();
    rig.index(&album);
    rig.refresh();
    assert!(!rig.roots().rows[0].needs_update);

    let four = XmpChange::Rating(Rating::new(4).expect("stars"));
    rig.env
        .vm
        .apply_metadata_command(ReviewCommand::metadata(&four, false).expect("a command"));
    rig.env.settle();
    rig.env.vm.next();
    rig.env.settle();
    *lock(&rig.env.picker.answer) = Some(sorted.clone());
    rig.env.vm.move_to_folder(true);
    rig.env.settle();
    assert!(Path::new(&sorted).join("2.jpg").exists(), "moved");
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.env.settle();

    assert_eq!(
        indexed(&rig, &album),
        [("1.jpg".to_owned(), 4), ("3.jpg".to_owned(), 5)]
    );
    assert_eq!(indexed(&rig, &sorted), [("2.jpg".to_owned(), 1)]);
    // The other photos of the new folder were never listed.
    rig.refresh();
    assert!(rig.roots().rows[0].needs_update);
    let note = search_texts::text("en", SearchText::NeedsUpdate);
    assert!(texts_of(&rig.built(PanelKind::LibraryRoots, "en")).contains(&note));

    rig.root(RootAction::Update(album));

    assert!(!rig.roots().rows[0].needs_update);
}

#[test]
fn an_index_with_a_damaged_photo_record_asks_for_no_update() {
    let mut rig = Rig::new(&[]);
    let album = rig.album.clone();
    rig.index(&album);
    rig.refresh();
    assert!(!rig.roots().rows[0].needs_update);
    let index = rig.env.root.join("data").join("library-index");
    let shard = serde_json::json!({
        "version": 1,
        "folder": album,
        "stale": {"reread": true},
        "photos": [{}],
    });
    std::fs::write(index.join(shard_file_name(&album)), shard.to_string()).expect("index");
    let (other, _) = rig.env.images("other", &["9.jpg"]);

    // Adding a folder reads the indexes again.
    rig.root(RootAction::Add(other));

    let rows = rig.roots().rows;
    let row = rows.iter().find(|row| row.path == album).expect("album");
    assert!(!row.needs_update);
}

#[test]
fn a_closed_searches_section_still_lists_a_library_filter_with_no_folder_open() {
    let mut rig = Rig::unopened(&[best()]);

    // A closed section is not among the wanted panels.
    rig.env.vm.want_panels(&[]);
    rig.env.settle();

    assert_eq!(rig.view().rows.len(), 1);
    let built = rig.built(PanelKind::Searches, "en");
    assert!(
        built
            .items
            .iter()
            .any(|item| matches!(item.kind, ItemKind::Header { .. }))
    );
}
