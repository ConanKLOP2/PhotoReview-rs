//! Saved filters of `MainViewModel` and their panel (view model level, no window). Rust-only, no C# counterpart.
//! `searches.json`, `collections.json` and the photos are under a `TempRoot`; the sidecars are a map in memory.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::search_texts::{self, SearchText};
use pr_app::menus::collections::CollectionAction;
use pr_app::viewmodels::main::{RuleField, SearchAction, SearchRow, SearchesView};
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, filter_bar, searches};
use pr_app::workspace::scene::{ItemKind, WidgetId};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::meta::{ExifMeta, SearchTexts, Stars, TextSearch, XmpMeta};
use pr_core::library::query::{MatchMode, Query, RatingRule, Rule};
use pr_core::library::searches::{SavedSearch, Scope, SearchEntry, SearchStore};
use pr_core::library::view::{Filter, SortKey, SortSpec};
use pr_core::metadata::{LabelNames, TextField};

use crate::support;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

/// Stars by file name, 0 when not listed; no EXIF.
#[derive(Default)]
struct Source {
    stars: Mutex<HashMap<String, u8>>,
}

impl MetadataSource for Source {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        let stars = lock(&self.stars).get(&MainEnv::leaf(photo)).copied().unwrap_or(0);
        let mut texts = SearchTexts::default();
        if MainEnv::leaf(photo) == "2.jpg" {
            texts.set(TextField::Caption, &["Boats at dawn".to_owned()]);
        }
        XmpMeta {
            rating: Stars::from_value(i64::from(stars)),
            texts: texts.into(),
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

fn stars(value: u8) -> Stars {
    Stars::from_value(i64::from(value))
}

fn search(name: &str, rule: Rule) -> SavedSearch {
    SavedSearch {
        name: name.to_owned(),
        scope: Scope::View,
        query: Query {
            match_mode: MatchMode::All,
            rules: vec![rule],
        },
        sort: None,
    }
}

fn best() -> SavedSearch {
    search("Best", Rule::Rating(RatingRule::AtLeast(stars(5))))
}

struct Rig {
    env: MainEnv,
    store: Arc<SearchStore>,
}

impl Rig {
    /// 1.jpg and 3.jpg have five stars, 2.jpg one; `saved` is stored before the panel reads the list.
    fn new(saved: &[SavedSearch]) -> Self {
        let mut env = MainEnv::new();
        let source = Arc::new(Source::default());
        lock(&source.stars).extend([("1.jpg", 5), ("2.jpg", 1), ("3.jpg", 5)].map(|(n, s)| (n.to_owned(), s)));
        env.vm.set_metadata_index(source, Arc::new(IdleGate));
        let data = env.root.join("data");
        let store = Arc::new(SearchStore::new(
            Arc::new(PhysicalFileSystem),
            data.join("searches.json"),
        ));
        for search in saved {
            store.save_as(search, None).expect("save");
        }
        env.vm.set_search_store(Arc::clone(&store));
        env.vm.set_collection_store(Arc::new(CollectionStore::new(
            Arc::new(PhysicalFileSystem),
            data.join("collections.json"),
        )));
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg", "3.jpg", "4.jpg"]);
        env.open(&folder);
        let mut rig = Self { env, store };
        rig.refresh();
        rig
    }

    fn refresh(&mut self) {
        self.env.settle();
        self.env.vm.want_panels(&[PanelKind::Searches]);
        self.env.settle();
    }

    fn view(&self) -> SearchesView {
        self.env.vm.saved_searches_view().expect("panel")
    }

    fn row(&self, name: &str) -> SearchRow {
        let view = self.view();
        view.rows
            .into_iter()
            .find(|row| row.name == name)
            .unwrap_or_else(|| panic!("no filter {name}"))
    }

    fn run(&mut self, action: SearchAction) {
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.apply_search_action(epoch, &action);
        self.refresh();
    }

    fn show(&mut self, name: &str) {
        self.run(SearchAction::Show(Some(name.to_owned())));
    }

    fn answer(&self, typed: Option<&str>) {
        *lock(&self.env.dialog.text_answer) = typed.map(str::to_owned);
    }

    fn listed(&self) -> Vec<String> {
        self.env.names()
    }

    fn stored(&self) -> Vec<SavedSearch> {
        self.store
            .load()
            .expect("load")
            .into_iter()
            .filter_map(|entry| match entry {
                SearchEntry::Ready(search) => Some(search),
                SearchEntry::Newer { .. } => None,
            })
            .collect()
    }

    fn built(&self, language: &str) -> (PanelSnapshot, Built) {
        let snapshot = panels::read(PanelKind::Searches, &self.env.vm, &ShellSnapshot::default());
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Searches.owner(), area, language);
        panels::build(&snapshot, &mut builder);
        (snapshot, builder.finish(false))
    }

    fn collect(&mut self, action: &CollectionAction) {
        let state = self.env.vm.collection_menu_state().expect("menu");
        self.env
            .vm
            .apply_collection_action(&state.photo, state.folder_epoch, action);
        self.refresh();
    }

    /// A click on the item with `index`, run through the panel.
    fn click(&mut self, index: u32) {
        self.click_in(PanelKind::Searches, index);
    }

    fn click_in(&mut self, kind: PanelKind, index: u32) {
        let snapshot = panels::read(kind, &self.env.vm, &ShellSnapshot::default());
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: kind.owner(),
                index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&outcome, None, &snapshot).expect("the item does something");
        panels::apply(&mut self.env.vm, &action);
        self.refresh();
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
fn a_saved_filter_shows_its_matches_in_its_order_and_keeps_narrowing_and_sorting() {
    let mut saved = best();
    saved.sort = Some(SortSpec {
        key: SortKey::Name,
        descending: true,
    });
    let mut rig = Rig::new(&[saved]);

    rig.click(searches::row_index("Best", 0));

    assert_eq!(rig.listed(), ["3.jpg", "1.jpg"]);
    assert_eq!(rig.env.vm.library_search(), Some("Best"));
    assert!(rig.row("Best").shown);

    let ascending = SortSpec {
        key: SortKey::Name,
        descending: false,
    };
    rig.env.vm.apply_library_view(Filter::default(), Some(ascending));
    rig.refresh();
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.library_search(), Some("Best"), "a sort keeps the filter");

    rig.env.vm.clear_library_view();
    rig.refresh();
    assert_eq!(rig.listed().len(), 4);
    assert_eq!(rig.env.vm.library_search(), None, "clearing the filter clears it");
}

#[test]
fn another_folder_drops_the_shown_filter() {
    let mut rig = Rig::new(&[best()]);
    rig.show("Best");

    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.refresh();

    assert_eq!(rig.env.vm.library_search(), None);
    assert_eq!(rig.listed(), ["9.jpg"]);
}

#[test]
fn a_filter_without_a_match_keeps_the_view_as_it_was() {
    let nothing = search("Nothing", Rule::NameContains("zzz".to_owned()));
    let mut rig = Rig::new(&[best(), nothing]);
    rig.show("Best");

    rig.show("Nothing");

    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
    assert_eq!(rig.env.vm.library_search(), Some("Best"));
    assert_eq!(rig.env.vm.status_text(), search_texts::text("en", SearchText::NoMatch));
}

#[test]
fn a_filter_of_a_newer_version_or_of_other_folders_is_listed_and_never_run() {
    let mut rig = Rig::new(&[]);
    let file = rig.env.root.join("data").join("searches.json");
    std::fs::create_dir_all(rig.env.root.join("data")).expect("data folder");
    std::fs::write(
        &file,
        r#"{"version":1,"searches":[
            {"name":"Later","scope":{"kind":"view"},"match":"all","rules":[{"field":"gps","op":"near","value":1}]},
            {"name":"Elsewhere","scope":{"kind":"folders","folders":["x"]},"match":"all",
             "rules":[{"field":"rating","op":"atLeast","value":4}]}]}"#,
    )
    .expect("write");
    // The list is read once per folder load.
    let (other, _) = rig.env.images("other", &["9.jpg"]);
    rig.env.open(&other);
    rig.refresh();

    let later = rig.row("Later");
    assert!(later.newer && !later.runnable);
    let elsewhere = rig.row("Elsewhere");
    assert!(!elsewhere.newer && !elsewhere.runnable);
    rig.show("Later");
    rig.show("Elsewhere");
    assert_eq!(rig.env.vm.library_search(), None);
    assert_eq!(rig.listed(), ["9.jpg"]);
    let (_, built) = rig.built("en");
    let index = searches::row_index("Later", 0);
    assert!(built.items.iter().any(|item| item.id.index == index && !item.enabled));
}

#[test]
fn the_count_appears_only_once_the_values_are_in_memory() {
    let mut rig = Rig::new(&[best()]);
    assert_eq!(rig.row("Best").count, None, "no sidecar was read");

    rig.show("Best");

    assert_eq!(rig.row("Best").count, Some(2));
}

#[test]
fn the_current_filter_is_saved_and_a_taken_name_asks_before_replacing() {
    let mut rig = Rig::new(&[]);
    assert!(!rig.view().can_save, "nothing is filtered");
    let five = Filter {
        ratings: vec![stars(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(five, None);
    rig.refresh();
    rig.answer(Some("Keepers"));

    rig.run(SearchAction::SaveCurrent);

    let keepers = search("Keepers", Rule::Rating(RatingRule::In(vec![stars(5)])));
    assert_eq!(rig.stored(), [keepers]);

    let one = Filter {
        ratings: vec![stars(1)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(one, None);
    rig.refresh();
    rig.answer(Some("keepers"));
    rig.run(SearchAction::SaveCurrent);

    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);
    let replaced = search("keepers", Rule::Rating(RatingRule::In(vec![stars(1)])));
    assert_eq!(rig.stored(), [replaced]);
}

#[test]
fn renaming_keeps_the_filter_shown_and_deleting_it_shows_all_again() {
    let mut rig = Rig::new(&[best()]);
    rig.show("Best");
    rig.answer(Some("Top"));

    rig.run(SearchAction::Rename("Best".to_owned()));

    assert_eq!(rig.env.vm.library_search(), Some("Top"));
    assert!(rig.row("Top").shown);

    rig.run(SearchAction::Delete("Top".to_owned()));

    assert!(rig.stored().is_empty());
    assert_eq!(rig.env.vm.library_search(), None);
    assert_eq!(rig.listed().len(), 4);
}

#[test]
fn a_renamed_collection_is_followed_and_a_deleted_one_warns() {
    let mut rig = Rig::new(&[search("Trip photos", Rule::Collection("Trip".to_owned()))]);
    rig.answer(Some("Trip"));
    rig.collect(&CollectionAction::New);
    rig.collect(&CollectionAction::Toggle("Trip".to_owned()));
    rig.show("Trip photos");
    assert_eq!(rig.listed(), ["1.jpg"]);
    assert!(!rig.row("Trip photos").missing_collection);

    rig.answer(Some("Journey"));
    rig.collect(&CollectionAction::Rename("Trip".to_owned()));

    assert_eq!(
        rig.stored(),
        [search("Trip photos", Rule::Collection("Journey".to_owned()))]
    );
    assert!(!rig.row("Trip photos").missing_collection);

    rig.collect(&CollectionAction::Delete("Journey".to_owned()));

    assert!(rig.row("Trip photos").missing_collection);
}

#[test]
fn the_editor_builds_a_filter_and_refuses_a_value_it_cannot_use() {
    let mut rig = Rig::new(&[]);
    rig.run(SearchAction::New);
    rig.run(SearchAction::Add(RuleField::Rating));
    rig.run(SearchAction::NextOperator(0));
    rig.answer(Some("1"));
    rig.run(SearchAction::ChangeValue(0));
    rig.answer(Some("9"));
    rig.run(SearchAction::ChangeValue(0));
    assert_eq!(rig.env.vm.status_text(), search_texts::text("en", SearchText::BadValue));
    rig.run(SearchAction::ToggleMatch);
    rig.answer(Some("img, dsc"));
    rig.run(SearchAction::Add(RuleField::Camera));

    let draft = rig.view().draft.expect("draft");
    let at_most = Rule::Rating(RatingRule::AtMost(stars(1)));
    let camera = Rule::Camera(vec!["img".to_owned(), "dsc".to_owned()]);
    assert_eq!(draft.rules, [at_most.clone(), camera]);

    rig.run(SearchAction::Remove(1));
    rig.answer(Some("Low"));
    rig.run(SearchAction::SaveDraft);

    assert!(rig.view().draft.is_none());
    let mut low = search("Low", at_most);
    low.query.match_mode = MatchMode::Any;
    assert_eq!(rig.stored(), [low]);
    rig.show("Low");
    assert_eq!(rig.listed(), ["2.jpg", "4.jpg"]);
}

#[test]
fn a_caption_condition_built_in_the_editor_is_saved_and_narrows_the_folder() {
    let mut rig = Rig::new(&[]);
    rig.run(SearchAction::New);
    rig.answer(Some(" DAWN "));
    rig.run(SearchAction::Add(RuleField::Caption));
    rig.answer(Some("Dawn"));
    rig.run(SearchAction::SaveDraft);

    let saved = search("Dawn", Rule::Text(TextSearch::Caption, "DAWN".to_owned()));
    assert_eq!(rig.stored(), [saved]);
    rig.show("Dawn");
    assert_eq!(rig.listed(), ["2.jpg"]);
}

#[test]
fn the_texts_are_in_english_and_vietnamese() {
    let mut rig = Rig::new(&[best()]);
    rig.run(SearchAction::New);

    for (language, title, save) in [
        ("en", "Saved filters", "Save current filter…"),
        ("vi", "Bộ lọc đã lưu", "Lưu bộ lọc hiện tại…"),
    ] {
        let (_, built) = rig.built(language);
        let texts = texts_of(&built);
        assert!(texts.iter().any(|text| text == title), "{texts:?}");
        assert!(texts.iter().any(|text| text == save), "{texts:?}");
    }
    for sentence in [
        SearchText::NewFilter,
        SearchText::AddRule,
        SearchText::NoMatch,
        SearchText::MissingCollection,
        SearchText::Newer,
    ] {
        assert_ne!(search_texts::text("en", sentence), search_texts::text("vi", sentence));
    }
}

#[test]
fn a_hand_request_that_still_waits_keeps_the_applied_view_for_a_filter_without_a_match() {
    let nothing = search("Nothing", Rule::NameContains("zzz".to_owned()));
    let mut rig = Rig::new(&[nothing]);
    let five = Filter {
        ratings: vec![stars(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(five.clone(), None);
    rig.refresh();
    let by_date = SortSpec {
        key: SortKey::CaptureDate,
        descending: false,
    };
    rig.env.vm.apply_library_view(five.clone(), Some(by_date));
    assert!(rig.env.vm.is_library_view_pending(), "no EXIF was read yet");

    rig.show("Nothing");

    assert_eq!(rig.env.vm.library_view(), Some((&five, None)));
    assert_eq!(rig.env.vm.library_search(), None);
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);
}

#[test]
fn the_filter_bar_clears_a_saved_filter() {
    let mut rig = Rig::new(&[best()]);
    rig.env.vm.switch_layout();
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.vm.apply_workspace_command(ReviewCommand::TOGGLE_FILTER_BAR);
    rig.show("Best");
    assert_eq!(rig.listed(), ["1.jpg", "3.jpg"]);

    rig.click_in(PanelKind::FilterBar, filter_bar::CLEAR);

    assert_eq!(rig.env.vm.library_search(), None);
    assert_eq!(rig.listed().len(), 4);
}

#[test]
fn the_open_editor_follows_a_renamed_collection() {
    let trip = search("Trip photos", Rule::Collection("Trip".to_owned()));
    let mut rig = Rig::new(&[trip]);
    rig.answer(Some("Trip"));
    rig.collect(&CollectionAction::New);
    rig.run(SearchAction::Edit("Trip photos".to_owned()));
    rig.answer(Some("Journey"));
    rig.collect(&CollectionAction::Rename("Trip".to_owned()));

    let journey = Rule::Collection("Journey".to_owned());
    assert_eq!(rig.view().draft.expect("draft").rules, std::slice::from_ref(&journey));
    rig.run(SearchAction::SaveDraft);

    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    assert!(rig.view().draft.is_none());
    assert_eq!(rig.stored(), [search("Trip photos", journey)]);
}

#[test]
fn an_edited_value_keeps_without_one_until_the_box_is_emptied() {
    let red = Some("Red".to_owned());
    let mixed = search("Mixed", Rule::Label(vec![None, red.clone()]));
    let mut rig = Rig::new(&[mixed]);
    rig.run(SearchAction::Edit("Mixed".to_owned()));

    rig.answer(Some("Red"));
    rig.run(SearchAction::ChangeValue(0));
    let kept = Rule::Label(vec![None, red]);
    assert_eq!(rig.view().draft.expect("draft").rules, [kept]);

    rig.answer(Some(""));
    rig.run(SearchAction::ChangeValue(0));
    let none = Rule::Label(vec![None]);
    assert_eq!(rig.view().draft.expect("draft").rules, [none]);
}

#[test]
fn a_window_close_waits_for_a_saved_filter_to_be_written() {
    let mut rig = Rig::new(&[]);
    let five = Filter {
        ratings: vec![stars(5)],
        ..Filter::default()
    };
    rig.env.vm.apply_library_view(five, None);
    rig.refresh();
    rig.answer(Some("Keepers"));
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.apply_search_action(epoch, &SearchAction::SaveCurrent);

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
    let keepers = search("Keepers", Rule::Rating(RatingRule::In(vec![stars(5)])));
    assert_eq!(rig.stored(), [keepers]);
}
