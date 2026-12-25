//! Keywords from Ctrl+K and the Keywords panel (view model level, no window). Rust-only, no C# counterpart. Photos under
//! a `TempRoot`; the sidecars are a map in memory. A click is a pointer outcome on an item of the panel.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
use pr_app::coordinators::metadata_index::{MetadataSource, PreloadGate};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, RectD, SizeD};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::localization::keyword_texts;
use pr_app::menus::library::LibraryAction;
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::builder::{Built, HEADER_INDEX, PanelBuilder, PanelUi};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::compute;
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, keywords};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_app::workspace::snapshot::{PanelCache, compose};
use pr_core::library::meta::{ExifMeta, XmpMeta};
use pr_core::metadata::{
    Flag, KeywordEdit, KeywordError, KeywordLists, Label, LabelNames, Rating, Replaced, XmpChange, XmpMetadata,
};
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};

use crate::support;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct IdleGate;

impl PreloadGate for IdleGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// The sidecars by file name, and every write asked for.
#[derive(Default)]
struct Disk {
    words: Mutex<HashMap<String, Vec<String>>>,
    refused: Mutex<HashSet<String>>,
    writes: Mutex<Vec<(String, KeywordEdit)>>,
}

impl Disk {
    fn set(&self, name: &str, words: &[&str]) {
        lock(&self.words).insert(name.to_owned(), words.iter().map(|word| (*word).to_owned()).collect());
    }

    fn words_of(&self, path: &str) -> Vec<String> {
        lock(&self.words).get(&MainEnv::leaf(path)).cloned().unwrap_or_default()
    }

    fn writes(&self) -> Vec<(String, KeywordEdit)> {
        lock(&self.writes).clone()
    }
}

impl MetadataWriter for Disk {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        _expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let XmpChange::Keywords(edit) = change else {
            return Ok(Replaced::Nothing);
        };
        lock(&self.writes).push((MainEnv::leaf(photo), edit.clone()));
        let lists = KeywordLists {
            words: self.words_of(photo),
            paths: Vec::new(),
        };
        let done = edit.resolved(&lists);
        if done.is_nothing() {
            return Ok(Replaced::Nothing);
        }
        lock(&self.words).insert(MainEnv::leaf(photo), done.applied(&lists).words);
        Ok(Replaced::Value {
            previous: XmpChange::Keywords(done.inverse()),
            written: XmpChange::Keywords(done),
        })
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        Some(XmpMetadata {
            keywords: self.words_of(photo).into(),
            keywords_refused: lock(&self.refused).contains(&MainEnv::leaf(photo)),
            ..XmpMetadata::default()
        })
    }
}

impl MetadataSource for Disk {
    fn exif(&self, _photo: &str) -> Option<ExifMeta> {
        None
    }

    fn label_names(&self) -> LabelNames {
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        XmpMeta {
            keywords: self.words_of(photo).into(),
            ..XmpMeta::default()
        }
    }
}

struct Rig {
    env: MainEnv,
    disk: Arc<Disk>,
}

impl Rig {
    /// `count` photos `0.jpg`, `1.jpg`, ... opened in the workspace Loupe; `words` fills the sidecars first.
    fn new(count: usize, rating: bool, words: impl FnOnce(&Disk)) -> Self {
        let names: Vec<String> = (0..count).map(|at| format!("{at}.jpg")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        Self::with_names(&names, rating, words)
    }

    fn with_names(names: &[&str], rating: bool, words: impl FnOnce(&Disk)) -> Self {
        let mut env = MainEnv::new();
        let disk = Arc::new(Disk::default());
        words(&disk);
        env.vm.set_metadata_index(disk.clone(), Arc::new(IdleGate));
        env.vm.set_metadata_writer(disk.clone(), rating);
        env.vm.set_workspace_store(
            Arc::new(NoStore),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (folder, _) = env.images("album", names);
        env.open(&folder);
        let mut rig = Self { env, disk };
        rig.refresh();
        rig
    }

    /// What a refresh of the window does until nothing moves.
    fn refresh(&mut self) {
        for _ in 0..3 {
            self.env.settle();
            self.env.vm.want_panels(&[PanelKind::Keywords]);
        }
        self.env.settle();
    }

    /// Reads the sidecars of the whole folder, as "Read photo information" does.
    fn read_all(&mut self) {
        let epoch = self.env.vm.folder_load_epoch();
        self.env.vm.apply_library_action(epoch, &LibraryAction::Read);
        self.refresh();
    }

    fn snapshot(&self) -> keywords::Snapshot {
        match panels::read(PanelKind::Keywords, &self.env.vm, &ShellSnapshot::default()) {
            PanelSnapshot::Keywords(snapshot) => snapshot,
            other => panic!("{other:?}"),
        }
    }

    fn built_in(&self, language: &str) -> Built {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 250.0,
            height: 600.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Keywords.owner(), area, language);
        panels::build(&PanelSnapshot::Keywords(self.snapshot()), &mut builder);
        builder.finish(false)
    }

    fn item(&self, text: &str) -> SceneItem {
        let built = self.built_in("en");
        let found = built.items.iter().find(|item| match &item.kind {
            ItemKind::Label { text: found }
            | ItemKind::Button { text: found, .. }
            | ItemKind::Check { text: found, .. } => found == text,
            _ => false,
        });
        found
            .unwrap_or_else(|| panic!("no {text} in {:?}", built.items))
            .clone()
    }

    fn checked(&self, text: &str) -> bool {
        match self.item(text).kind {
            ItemKind::Check { checked, .. } => checked,
            other => panic!("{other:?}"),
        }
    }

    fn action(&self, text: &str) -> Option<PanelAction> {
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::Keywords.owner(),
                index: self.item(text).id.index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        panels::action(&outcome, None, &PanelSnapshot::Keywords(self.snapshot()))
    }

    fn click(&mut self, text: &str) {
        let action = self.action(text).expect("the item does something");
        panels::apply(&mut self.env.vm, &action);
        self.refresh();
    }

    fn answer(&self, typed: Option<&str>) {
        *lock(&self.env.dialog.text_answer) = typed.map(str::to_owned);
    }

    fn prompt(&mut self) {
        self.env.vm.prompt_keywords();
        self.refresh();
    }

    fn select_all(&mut self) {
        self.env.vm.select_all_shown();
        self.refresh();
    }

    fn confirmations(&self) -> usize {
        lock(&self.env.dialog.confirmations).len()
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }
}

fn adding(name: &str, words: &[&str]) -> (String, KeywordEdit) {
    let words = words.iter().map(|word| (*word).to_owned()).collect();
    (name.to_owned(), KeywordEdit::adding(words))
}

#[test]
fn ctrl_k_adds_keywords_with_the_default_bindings_and_bare_k_stays_keep_zoom() {
    let actions = ReviewAction::defaults(&|n| format!("Action {n}"), "Backup");
    let router = ShortcutRouter::from_settings(&ShortcutMappings::default(), &actions);
    let classic = RouteState {
        rating_enabled: true,
        survey: SurveyKeys::Closed,
        ..RouteState::new(false, true)
    };
    let press = |modifiers, state| router.try_resolve(KeyId::K, KeyId::NONE, modifiers, state);
    let add = Some(ReviewCommand::ADD_KEYWORDS);

    assert_eq!(press(KeyModifiers::CONTROL, classic), add);
    assert_eq!(
        press(KeyModifiers::NONE, classic),
        Some(ReviewCommand::TOGGLE_KEEP_ZOOM)
    );
    for workspace in [WorkspaceKeys::Loupe, WorkspaceKeys::Grid, WorkspaceKeys::Develop] {
        let state = RouteState {
            workspace,
            is_edit_mode: workspace == WorkspaceKeys::Develop,
            ..classic
        };
        assert_eq!(press(KeyModifiers::CONTROL, state), add, "{workspace:?}");
    }
    let off = [
        RouteState {
            rating_enabled: false,
            ..classic
        },
        RouteState {
            survey: SurveyKeys::Open,
            ..classic
        },
        RouteState {
            is_edit_mode: true,
            ..classic
        },
        RouteState {
            workspace: WorkspaceKeys::Crop,
            is_edit_mode: true,
            ..classic
        },
    ];
    for state in off {
        assert_ne!(press(KeyModifiers::CONTROL, state), add, "{state:?}");
    }
    assert!(ReviewCommandType::AddKeywords.ignores_auto_repeat());
    assert!(ReviewCommandType::AddKeywords.takes_selection());
}

#[test]
fn typed_words_are_added_in_the_spelling_the_folder_uses() {
    let mut rig = Rig::new(2, true, |disk| disk.set("1.jpg", &["beach"]));
    rig.read_all();
    rig.answer(Some("Beach , sea"));

    rig.prompt();

    assert_eq!(rig.disk.writes(), [adding("0.jpg", &["beach", "sea"])]);
    assert_eq!(
        *lock(&rig.env.dialog.text_prompts),
        [(keyword_texts::dialog_title("en"), String::new())]
    );
}

#[test]
fn a_wrong_entry_tells_why_and_cancel_or_an_empty_one_does_nothing() {
    let mut rig = Rig::new(1, true, |_| {});

    rig.answer(Some("a|b"));
    rig.prompt();
    assert_eq!(
        rig.env.vm.status_text(),
        keyword_texts::refused("en", &KeywordError::Hierarchy)
    );

    let status = rig.env.vm.status_text();
    for typed in [None, Some(" , ; ")] {
        rig.answer(typed);
        rig.prompt();
    }
    assert_eq!(rig.env.vm.status_text(), status);
    assert!(rig.disk.writes().is_empty());
}

#[test]
fn nothing_is_written_when_the_photo_selection_or_folder_changed_under_the_box() {
    let changed = keyword_texts::photo_changed("en");
    let mut rig = Rig::new(3, true, |_| {});

    let (_, asked) = rig.env.vm.begin_keyword_prompt();
    let asked = asked.expect("a box");
    rig.env.vm.next();
    rig.refresh();
    rig.env.vm.finish_keyword_prompt(&asked, Some("x"));
    assert_eq!(rig.env.vm.status_text(), changed);

    rig.env.vm.set_status_text("");
    rig.select_all();
    let (_, asked) = rig.env.vm.begin_keyword_prompt();
    let asked = asked.expect("a box");
    let epoch = rig.env.vm.folder_load_epoch();
    let first = rig.env.vm.catalog().path_at(0).to_owned();
    rig.env.vm.select_photo(&first, epoch, SelectKind::Toggle);
    rig.refresh();
    rig.env.vm.finish_keyword_prompt(&asked, Some("x"));
    assert_eq!(rig.env.vm.status_text(), changed);

    rig.env.vm.set_status_text("");
    let (_, asked) = rig.env.vm.begin_keyword_prompt();
    let asked = asked.expect("a box");
    rig.env.clock.next_folder();
    rig.env.vm.finish_keyword_prompt(&asked, Some("x"));
    assert_eq!(rig.env.vm.status_text(), changed);

    assert!(rig.disk.writes().is_empty());
    assert_eq!(rig.confirmations(), 0);
}

#[test]
fn a_word_of_some_selected_photos_is_added_to_all_then_removed_from_all() {
    let mut rig = Rig::new(5, true, |disk| {
        for name in ["0.jpg", "1.jpg", "2.jpg"] {
            disk.set(name, &["x"]);
        }
    });
    rig.select_all();
    assert_eq!(rig.snapshot().unread, 0);
    assert!(!rig.checked("x (3/5)"));

    rig.click("x (3/5)");

    assert_eq!(rig.confirmations(), 1);
    assert_eq!(rig.disk.writes().len(), 5);
    // The written photos were unknown to the index until the panel asked again.
    assert_eq!(rig.snapshot().unread, 0);
    assert!(rig.checked("x"));

    rig.click("x");

    assert_eq!(rig.confirmations(), 2);
    for at in 0..5 {
        assert!(rig.disk.words_of(&format!("{at}.jpg")).is_empty(), "{at}");
    }
    assert!(rig.snapshot().rows.is_empty());
}

#[test]
fn a_click_of_the_panel_of_another_photo_does_nothing() {
    let mut rig = Rig::new(2, true, |disk| disk.set("0.jpg", &["x"]));
    let action = rig.action("x").expect("a row");
    rig.env.vm.next();
    rig.refresh();
    assert_eq!(rig.current(), "1.jpg");

    assert!(panels::apply(&mut rig.env.vm, &action).is_empty());
    rig.refresh();

    assert!(rig.disk.writes().is_empty());
}

#[test]
fn nothing_is_written_while_keys_wait_for_the_explorer_order() {
    let mut rig = Rig::new(2, true, |disk| disk.set("0.jpg", &["x"]));
    let folder_paths: Vec<String> = (0..2).map(|at| rig.env.vm.catalog().path_at(at).to_owned()).collect();
    let folder = std::path::Path::new(&folder_paths[0])
        .parent()
        .expect("folder")
        .to_string_lossy()
        .into_owned();
    rig.env.explorer.set_order(folder_paths.clone());
    rig.env.vm.open_folder(&folder, Some(&folder_paths[0])).expect("open");
    rig.env
        .settle_holding("the opened file to be presented", &["Explorer"], |_| false);
    let target = rig.env.vm.keyword_target().expect("a photo");
    rig.env.vm.next();
    rig.answer(Some("y"));

    rig.env.vm.set_keyword(&target, "x", false);
    rig.env.vm.prompt_keywords();

    assert_eq!(
        rig.env.vm.status_text(),
        feature_texts::english(FeatureText::ActionNotRun)
    );
    assert!(lock(&rig.env.dialog.text_prompts).is_empty());
    rig.refresh();
    assert!(rig.disk.writes().is_empty());
}

#[test]
fn moving_through_the_photos_does_not_count_the_folder_again() {
    let mut rig = Rig::new(50, true, |disk| disk.set("0.jpg", &["x"]));
    let counted = rig.env.vm.panel_states().keywords.recounts();

    for _ in 0..49 {
        rig.env.vm.next();
        rig.env.settle();
        rig.env.vm.want_panels(&[PanelKind::Keywords]);
    }
    rig.refresh();

    assert_eq!(rig.current(), "49.jpg");
    assert_eq!(rig.env.vm.panel_states().keywords.recounts(), counted);
    assert!(rig.env.vm.want_panels(&[PanelKind::Keywords]).is_empty());
}

#[test]
fn suggestions_leave_out_what_the_photo_has_and_stop_at_twelve() {
    let many: Vec<String> = (0..14).map(|at| format!("w{at:02}")).collect();
    let mut second = vec!["all", "b"];
    second.extend(many.iter().map(String::as_str));
    let mut rig = Rig::new(3, true, |disk| {
        disk.set("0.jpg", &["all", "a"]);
        disk.set("1.jpg", &second);
        disk.set("2.jpg", &["w00"]);
    });
    rig.read_all();

    let expected = [
        "w00", "b", "w01", "w02", "w03", "w04", "w05", "w06", "w07", "w08", "w09", "w10",
    ];
    assert_eq!(rig.snapshot().suggestions, expected);
    assert!(!rig.checked("b"));

    rig.click("b");

    assert_eq!(rig.disk.writes(), [adding("0.jpg", &["b"])]);
    assert!(rig.checked("b"));
}

#[test]
fn words_beyond_thirty_show_as_a_number() {
    let many: Vec<String> = (0..35).map(|at| format!("w{at:02}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let rig = Rig::new(1, true, |disk| disk.set("0.jpg", &many));

    let snapshot = rig.snapshot();

    assert_eq!((snapshot.rows.len(), snapshot.more), (30, 5));
    rig.item(&keyword_texts::more("en", 5));
}

#[test]
fn unreadable_keywords_show_only_a_notice_and_add_is_off() {
    let rig = Rig::new(1, true, |disk| {
        lock(&disk.refused).insert("0.jpg".to_owned());
    });

    rig.item(&keyword_texts::unreadable("en"));
    assert!(!rig.item(&keyword_texts::add_button("en")).enabled);
    assert_eq!(rig.action(&keyword_texts::add_button("en")), None);
}

#[test]
fn the_add_button_asks_for_words() {
    let mut rig = Rig::new(1, true, |_| {});
    rig.item(&keyword_texts::none("en"));
    rig.answer(Some("sea"));

    rig.click(&keyword_texts::add_button("en"));

    assert_eq!(rig.disk.writes(), [adding("0.jpg", &["sea"])]);
    assert!(rig.checked("sea"));
}

#[test]
fn ratings_off_and_the_classic_layout_have_no_items() {
    let rig = Rig::new(1, false, |disk| disk.set("0.jpg", &["x"]));
    assert_eq!(rig.snapshot(), keywords::Snapshot::default());
    assert!(rig.built_in("en").items.is_empty());

    let mut rig = Rig::new(1, true, |_| {});
    rig.env.vm.switch_layout();
    rig.refresh();
    let info = rig.env.vm.workspace_frame_info();
    let client = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    assert!(panels::visible(&info.chrome, &compute(client, 1.0, &info.chrome)).is_empty());
}

#[test]
fn a_very_long_word_stays_in_the_column_in_both_languages() {
    let long = "very-long-keyword-".repeat(20);
    let mut rig = Rig::new(2, true, |disk| {
        disk.set("0.jpg", &[long.as_str()]);
        disk.set("1.jpg", &[&format!("other-{long}")]);
    });
    rig.read_all();
    let client = SizeD {
        width: 1024.0,
        height: 720.0,
    };
    for language in ["en", "vi"] {
        let mut info = rig.env.vm.workspace_frame_info();
        language.clone_into(&mut info.language);
        let layout = compute(client, 1.0, &info.chrome);
        let column = layout.right.expect("the right column");
        let mut cache = PanelCache::default();
        cache.refresh(
            &rig.env.vm,
            &ShellSnapshot::default(),
            &panels::visible(&info.chrome, &layout),
        );
        let composed = compose(&info, &cache, &mut PanelUi::default(), client, 1.0, None);
        let items: Vec<SceneItem> = composed
            .scene
            .items()
            .filter(|(item, _)| item.id.owner == PanelKind::Keywords.owner() && item.id.index != HEADER_INDEX)
            .map(|(item, _)| item.clone())
            .collect();
        assert_eq!(
            items.len(),
            4,
            "{language}: the word, add, the title of the suggestions, one"
        );
        for item in items {
            assert!(
                item.rect.x >= column.x && item.rect.right() <= column.right(),
                "{item:?}"
            );
        }
    }
}

#[test]
fn a_rating_flag_or_label_key_does_not_count_the_folder_again() {
    let mut rig = Rig::new(2, true, |disk| disk.set("1.jpg", &["x"]));
    rig.read_all();
    let counted = rig.env.vm.panel_states().keywords.recounts();

    for change in [
        XmpChange::Rating(Rating::new(3).expect("stars")),
        XmpChange::Flag(Flag::Picked),
        XmpChange::Label(Some(Label::Red)),
    ] {
        rig.env.vm.apply_metadata(change, false);
        rig.refresh();
    }

    assert_eq!(rig.env.vm.panel_states().keywords.recounts(), counted);
}

#[test]
fn a_written_photo_stays_in_the_folders_words() {
    let mut rig = Rig::new(2, true, |_| {});
    rig.read_all();
    rig.answer(Some("sea"));
    rig.prompt();
    rig.env.vm.next();
    rig.refresh();
    assert_eq!(rig.current(), "1.jpg");

    assert_eq!(rig.snapshot().suggestions, ["sea"]);
    rig.answer(Some("Sea"));
    rig.prompt();

    assert_eq!(
        rig.disk.writes(),
        [adding("0.jpg", &["sea"]), adding("1.jpg", &["sea"])]
    );
}

#[test]
fn a_fully_read_selection_is_not_asked_for() {
    let mut rig = Rig::new(3, true, |_| {});
    rig.read_all();

    rig.select_all();

    assert_eq!(rig.snapshot().unread, 0);
    assert_eq!(rig.env.vm.panel_states().keywords.asks(), 0);
}

#[test]
fn a_step_inside_a_selection_does_not_count_its_words_again() {
    let mut rig = Rig::new(3, true, |disk| disk.set("0.jpg", &["x"]));
    rig.select_all();
    let counted = rig.env.vm.panel_states().keywords.counts();
    let rows = rig.snapshot().rows;

    rig.env.vm.next();
    rig.env.vm.want_panels(&[PanelKind::Keywords]);
    rig.refresh();

    assert_eq!(rig.current(), "1.jpg");
    assert_eq!(rig.env.vm.selected_count(), 3);
    assert_eq!(rig.env.vm.panel_states().keywords.counts(), counted);
    assert_eq!(rig.snapshot().rows, rows);

    rig.answer(Some("sea"));
    rig.prompt();

    assert!(rig.env.vm.panel_states().keywords.counts() > counted);
    let snapshot = rig.snapshot();
    let sea = snapshot.rows.iter().find(|row| row.word == "sea").expect("the word");
    assert_eq!((sea.have, snapshot.total), (3, 3));
}

#[test]
fn the_other_compare_cell_shows_its_own_words() {
    let mut rig = Rig::with_names(&["photo.jpg", "photo (1).jpg"], true, |disk| {
        disk.set("photo.jpg", &["x"])
    });
    if !rig.env.vm.compare().is_visible() {
        rig.env.vm.toggle_compare();
        rig.refresh();
    }
    let left = rig.env.vm.compare().left_path().expect("left").to_owned();
    let right = rig.env.vm.compare().right_path().expect("right").to_owned();
    let left_has_words = MainEnv::leaf(&left) == "photo.jpg";
    let (other, other_is_left) = if left_has_words {
        rig.env.vm.select_compare_left();
        (right, false)
    } else {
        rig.env.vm.select_compare_right();
        (left, true)
    };
    rig.refresh();
    let visible = [PanelKind::Keywords];
    let mut cache = PanelCache::default();
    cache.refresh(&rig.env.vm, &ShellSnapshot::default(), &visible);

    if other_is_left {
        rig.env.vm.select_compare_left();
    } else {
        rig.env.vm.select_compare_right();
    }
    // The one refresh the click leads to: the read of an unrated photo asks for no other.
    rig.env.vm.want_panels(&visible);
    cache.refresh(&rig.env.vm, &ShellSnapshot::default(), &visible);

    let Some(PanelSnapshot::Keywords(snapshot)) = cache.get(PanelKind::Keywords) else {
        panic!("no keywords panel");
    };
    let target = snapshot.target.as_ref().expect("a photo");
    assert_eq!(target.photos, [other]);
    assert!(snapshot.rows.is_empty(), "{:?}", snapshot.rows);
}
