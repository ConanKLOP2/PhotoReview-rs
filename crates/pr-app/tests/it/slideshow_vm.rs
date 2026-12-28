//! The slideshow in the real view model over a fake timer, a fake display request and a fake store. Rust-only, no C#
//! counterpart.

use crate::support;

use std::any::Any;
use std::collections::BTreeSet;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_app::localization::slideshow_texts as texts;
use pr_app::menus::collections::CollectionAction;
use pr_app::menus::model::MenuItemModel;
use pr_app::viewmodels::main::{KeepAwake, SelectKind, SlideTimer, SlideshowSettings, SlideshowStore, WorkspaceStore};
use pr_app::workspace::layout::WorkspaceView;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
use pr_core::model::LoadingMode;
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::{RenderScale, ToneRecipe};
use serde_json::{Map, json};
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::{Gate, SizedDecoder, lock};

type Fire = Box<dyn FnOnce() + Send>;

struct Wait {
    time: Duration,
    fire: Option<Fire>,
    cancelled: Arc<AtomicBool>,
}

#[derive(Default)]
struct FakeTimer(Mutex<Vec<Wait>>);

struct Handle(Arc<AtomicBool>);

impl Drop for Handle {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

impl SlideTimer for FakeTimer {
    fn start(&self, time: Duration, fire: Fire) -> Box<dyn Send> {
        let cancelled = Arc::new(AtomicBool::new(false));
        lock(&self.0).push(Wait {
            time,
            fire: Some(fire),
            cancelled: Arc::clone(&cancelled),
        });
        Box::new(Handle(cancelled))
    }
}

impl FakeTimer {
    /// Waits started so far.
    fn started(&self) -> usize {
        lock(&self.0).len()
    }

    /// Waits neither cancelled nor ended.
    fn live(&self) -> Vec<usize> {
        lock(&self.0)
            .iter()
            .enumerate()
            .filter(|(_, wait)| wait.fire.is_some() && !wait.cancelled.load(Ordering::SeqCst))
            .map(|(index, _)| index)
            .collect()
    }

    fn time(&self, index: usize) -> Duration {
        lock(&self.0)[index].time
    }

    /// Ends the wait `index`, also a cancelled one (an answer that was already on its way).
    fn fire(&self, index: usize) {
        let fire = lock(&self.0)[index].fire.take();
        if let Some(fire) = fire {
            fire();
        }
    }
}

struct FakeAwake(Arc<AtomicUsize>);

struct Held(Arc<AtomicUsize>);

impl KeepAwake for FakeAwake {
    fn hold(&self) -> Box<dyn Any> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::new(Held(Arc::clone(&self.0)))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FakeStore(Mutex<SlideshowSettings>);

impl SlideshowStore for FakeStore {
    fn load(&self) -> SlideshowSettings {
        *lock(&self.0)
    }

    fn save(&self, value: &SlideshowSettings) -> io::Result<()> {
        *lock(&self.0) = *value;
        Ok(())
    }
}

struct NoWorkspaceStore;

impl WorkspaceStore for NoWorkspaceStore {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    timer: Arc<FakeTimer>,
    awake: Arc<AtomicUsize>,
    store: Arc<FakeStore>,
    files: Vec<String>,
}

impl Rig {
    /// A folder of `names` on screen with the slideshow connected.
    fn with(names: &[&str], settings: SlideshowSettings, options: EnvOptions) -> Self {
        let mut env = MainEnv::with_options(options);
        let timer = Arc::new(FakeTimer::default());
        let awake = Arc::new(AtomicUsize::new(0));
        let store = Arc::new(FakeStore(Mutex::new(settings)));
        env.vm.set_slideshow_timer(timer.clone());
        env.vm.set_slideshow_keep_awake(Box::new(FakeAwake(Arc::clone(&awake))));
        env.vm.set_slideshow_store(store.clone());
        let (folder, files) = env.images("show", names);
        env.open(&folder);
        Self {
            env,
            timer,
            awake,
            store,
            files,
        }
    }

    fn new(names: &[&str]) -> Self {
        Self::with(names, SlideshowSettings::default(), EnvOptions::default())
    }

    fn workspace(&mut self) {
        let settings = WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        };
        self.env.vm.set_workspace_store(Arc::new(NoWorkspaceStore), settings);
        self.env.settle();
    }

    fn run(&mut self, name: &str) {
        self.env.vm.apply_feature(&format!("Feature.Slideshow.{name}"));
        self.env.settle();
    }

    fn key(&mut self, key: FeatureKey) {
        self.env.vm.apply_feature_command(ReviewCommand::feature(key));
        self.env.settle();
    }

    /// The running wait ends.
    fn tick(&mut self) {
        let live = self.timer.live();
        assert_eq!(live.len(), 1, "one photo, one wait");
        self.timer.fire(live[0]);
        self.env.settle();
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    fn running(&self) -> bool {
        self.env.vm.feature_keys().contains(FeatureKey::SlideStop)
    }

    fn full_screen(&self) -> bool {
        self.env.vm.viewer().borrow().is_fullscreen()
    }

    fn overlay(&self) -> bool {
        self.env.vm.settings().show_info_overlay
    }

    fn awake(&self) -> usize {
        self.awake.load(Ordering::SeqCst)
    }

    fn assert_put_back(&self) {
        assert!(!self.running());
        assert!(!self.full_screen());
        assert!(self.overlay());
        assert_eq!(self.awake(), 0);
        assert!(self.timer.live().is_empty());
    }
}

fn original_mode(decoder: Arc<SizedDecoder>) -> EnvOptions {
    EnvOptions {
        decoder,
        settings: Box::new(|settings| settings.loading_mode = Some(LoadingMode::Original)),
        ..EnvOptions::default()
    }
}

#[test]
fn a_show_is_full_screen_without_overlay_and_stop_puts_both_back() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    assert!(!rig.running());

    rig.run("Start");

    assert!(rig.running());
    assert!(rig.full_screen());
    assert!(!rig.overlay());
    assert_eq!(rig.awake(), 1);
    assert_eq!(rig.timer.started(), 1);
    assert_eq!(rig.timer.time(0), Duration::from_secs(5));

    rig.run("Stop");

    rig.assert_put_back();
}

#[test]
fn each_wait_shows_the_next_photo_and_the_list_wraps() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.run("Start");

    for expected in ["b.jpg", "c.jpg", "a.jpg"] {
        rig.tick();
        assert_eq!(rig.current(), expected);
        assert!(rig.running());
    }
}

#[test]
fn without_repeat_the_show_ends_after_the_last_photo() {
    let settings = SlideshowSettings {
        repeat: false,
        ..SlideshowSettings::default()
    };
    let mut rig = Rig::with(&["a.jpg", "b.jpg"], settings, EnvOptions::default());
    rig.run("Start");

    rig.tick();
    rig.tick();

    assert_eq!(rig.current(), "b.jpg");
    rig.assert_put_back();
}

#[test]
fn one_photo_stays_and_is_timed_again() {
    let mut rig = Rig::new(&["a.jpg"]);
    rig.run("Start");

    rig.tick();

    assert_eq!(rig.current(), "a.jpg");
    assert!(rig.running());
    assert_eq!(rig.timer.live().len(), 1);
}

#[test]
fn an_empty_list_starts_nothing() {
    let mut rig = Rig::new(&[]);

    rig.run("Start");

    assert!(!rig.running());
    assert_eq!(rig.timer.started(), 0);
    assert!(rig.env.vm.feature_menu().is_empty());
}

#[test]
fn the_time_of_a_photo_starts_only_once_it_is_on_screen() {
    let decoder = SizedDecoder::new();
    let gate = decoder.gate("b.jpg");
    let mut rig = Rig::with(
        &["a.jpg", "b.jpg"],
        SlideshowSettings::default(),
        original_mode(Arc::clone(&decoder)),
    );
    rig.run("Start");
    assert_eq!(rig.timer.started(), 1);

    rig.timer.fire(0);
    let waiting = Arc::clone(&decoder);
    rig.env
        .settle_until("the decode of b", move |_| waiting.original_decodes("b.jpg") > 0);
    rig.env.pump();

    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.timer.started(), 1);

    gate.open();
    rig.env.settle();

    assert_eq!(rig.timer.started(), 2);
}

#[test]
fn a_manual_step_restarts_the_time_and_the_old_answer_is_dropped() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.run("Start");

    rig.env.vm.next();
    rig.env.settle();

    assert_eq!(rig.timer.started(), 2);
    assert_eq!(rig.timer.live(), vec![1]);
    rig.timer.fire(0);
    rig.env.settle();
    assert_eq!(rig.current(), "b.jpg");
    assert_eq!(rig.timer.live(), vec![1]);
}

#[test]
fn space_pauses_and_resumes_and_escape_stops() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    assert!(!rig.env.vm.feature_keys().contains(FeatureKey::SlidePause));
    rig.run("Start");

    rig.key(FeatureKey::SlidePause);
    assert!(rig.running());
    assert!(rig.timer.live().is_empty());

    rig.key(FeatureKey::SlidePause);
    assert_eq!(rig.timer.live().len(), 1);

    rig.key(FeatureKey::SlideStop);
    rig.assert_put_back();
}

#[test]
fn what_the_user_changed_during_the_show_stays() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.run("Start");

    rig.env.vm.exit_fullscreen();
    rig.env.vm.toggle_info_overlay();
    rig.env.settle();
    rig.run("Stop");

    assert!(!rig.full_screen());
    assert!(rig.overlay());
}

#[test]
fn a_full_screen_window_without_overlay_stays_so() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.env.vm.toggle_fullscreen();
    rig.env.vm.toggle_info_overlay();
    rig.env.settle();

    rig.run("Start");
    rig.run("Stop");

    assert!(rig.full_screen());
    assert!(!rig.overlay());
}

#[test]
fn another_folder_ends_the_show() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.run("Start");

    let (other, _) = rig.env.images("other", &["x.jpg"]);
    rig.env.open(&other);

    rig.assert_put_back();
}

#[test]
fn the_survey_ends_the_show() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.run("Start");

    rig.env.vm.toggle_survey();
    rig.env.settle();

    rig.assert_put_back();
}

#[test]
fn a_dialog_ends_the_show() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.run("Start");
    rig.env.vm.show_settings();
    rig.env.settle();
    rig.assert_put_back();

    rig.run("Start");
    rig.env.vm.prompt_rename_current();
    rig.env.settle();
    rig.assert_put_back();
}

#[test]
fn closing_the_window_releases_the_display_and_puts_the_overlay_back() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.run("Start");

    rig.env.vm.close_session();

    rig.assert_put_back();
}

#[test]
fn the_show_goes_on_after_a_delete() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.run("Start");

    rig.env.vm.recycle();
    rig.env.settle();

    assert_eq!(rig.env.bin.recycled(), vec![rig.files[0].clone()]);
    assert_eq!(rig.current(), "b.jpg");
    assert!(rig.running());
    rig.tick();
    assert_eq!(rig.current(), "c.jpg");
}

#[test]
fn a_photo_that_does_not_load_is_passed() {
    let decoder = SizedDecoder::new();
    decoder.fail("b.jpg");
    let mut rig = Rig::with(
        &["a.jpg", "b.jpg", "c.jpg"],
        SlideshowSettings::default(),
        original_mode(decoder),
    );
    rig.run("Start");

    rig.tick();

    assert_eq!(rig.current(), "c.jpg");
    assert!(rig.running());
    assert_eq!(rig.timer.live().len(), 1);
}

#[test]
fn a_list_of_broken_photos_ends_the_show_with_a_status() {
    let decoder = SizedDecoder::new();
    for name in ["a.jpg", "b.jpg", "c.jpg"] {
        decoder.fail(name);
    }
    let mut rig = Rig::with(
        &["a.jpg", "b.jpg", "c.jpg"],
        SlideshowSettings::default(),
        original_mode(decoder),
    );

    rig.run("Start");

    assert_eq!(rig.timer.started(), 0);
    assert_eq!(rig.env.vm.status_text(), texts::none_shown("en"));
    rig.assert_put_back();
}

#[test]
fn a_random_order_shows_every_photo_once_a_round() {
    let names = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"];
    let settings = SlideshowSettings {
        shuffle: true,
        ..SlideshowSettings::default()
    };
    let mut rig = Rig::with(&names, settings, EnvOptions::default());
    rig.run("Start");

    let mut shown = vec![rig.current()];
    for _ in 1..names.len() * 6 {
        rig.tick();
        shown.push(rig.current());
    }

    for round in shown.chunks(names.len()) {
        assert_eq!(round.iter().collect::<BTreeSet<_>>().len(), names.len(), "{shown:?}");
    }
    assert!(shown.windows(2).all(|pair| pair[0] != pair[1]), "{shown:?}");
    // Not the list order: chance alone follows it for all 29 steps less than once in 10^10 runs.
    let following = |name: &str| {
        names
            .iter()
            .position(|known| *known == name)
            .map(|at| names[(at + 1) % names.len()])
    };
    assert!(
        shown
            .windows(2)
            .any(|pair| following(&pair[0]) != Some(pair[1].as_str())),
        "{shown:?}"
    );
}

#[test]
fn a_random_order_keeps_a_good_photo_among_broken_ones() {
    let decoder = SizedDecoder::new();
    decoder.fail("b.jpg");
    decoder.fail("c.jpg");
    let settings = SlideshowSettings {
        shuffle: true,
        ..SlideshowSettings::default()
    };
    let mut rig = Rig::with(&["a.jpg", "b.jpg", "c.jpg"], settings, original_mode(decoder));
    rig.run("Start");

    for _ in 0..20 {
        rig.tick();
        assert_eq!(rig.current(), "a.jpg");
        assert!(rig.running());
    }
}

/// A selection of the workspace layout: the first photo, on screen, and those of `others`.
fn selecting(names: &[&str], others: &[usize]) -> Rig {
    let mut rig = Rig::new(names);
    rig.workspace();
    for &other in others {
        let epoch = rig.env.vm.folder_load_epoch();
        rig.env.vm.select_photo(&rig.files[other], epoch, SelectKind::Toggle);
        rig.env.settle();
    }
    assert_eq!(rig.env.vm.selected_count(), others.len() + 1);
    rig
}

#[test]
fn a_stop_on_a_photo_outside_the_selection_selects_it_again() {
    let mut rig = selecting(&["a.jpg", "b.jpg", "c.jpg"], &[2]);
    rig.run("Start");

    rig.env.vm.next();
    rig.env.settle();
    assert_eq!(rig.current(), "b.jpg");
    rig.run("Stop");

    assert_eq!(rig.env.vm.selected_count(), 2);
    assert_eq!(rig.current(), "a.jpg");
}

#[test]
fn a_delete_in_a_show_of_a_selection_goes_to_the_next_selected_photo() {
    let mut rig = selecting(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"], &[2, 3]);
    rig.run("Start");

    rig.env.vm.recycle();
    rig.env.settle();

    assert_eq!(rig.env.bin.recycled(), vec![rig.files[0].clone()]);
    assert_eq!(rig.current(), "c.jpg");
    rig.run("Stop");
    assert_eq!(rig.env.vm.selected_count(), 2);
}

#[test]
fn another_view_ends_a_paused_show_at_once() {
    let mut rig = selecting(&["a.jpg", "b.jpg", "c.jpg"], &[2]);
    rig.run("Start");
    rig.key(FeatureKey::SlidePause);

    // No pump.
    rig.env.vm.show_view(WorkspaceView::Grid);

    assert!(!rig.full_screen());
    assert!(rig.overlay());
    assert_eq!(rig.awake(), 0);
    assert_eq!(rig.env.vm.selected_count(), 2);
}

#[test]
fn a_dialog_not_about_the_photo_puts_the_selection_and_the_view_back() {
    let mut rig = selecting(&["a.jpg", "b.jpg", "c.jpg"], &[2]);
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();

    rig.run("Start");
    rig.env.vm.show_settings();
    rig.env.settle();
    assert_eq!(rig.env.vm.workspace_keys(), WorkspaceKeys::Grid);
    assert_eq!(rig.env.vm.selected_count(), 2);

    rig.run("Start");
    rig.env.vm.pick_and_open_folder();
    rig.env.settle();
    rig.assert_put_back();
    assert_eq!(rig.env.vm.selected_count(), 2);
}

/// Every photo named in it is edited.
struct EditedPhotos(&'static str);

impl EditSource for EditedPhotos {
    fn lookup(&self, photo: &str) -> EditAnswer {
        if photo.ends_with(self.0) {
            EditAnswer::Edit(EditLook {
                tone: ToneRecipe {
                    exposure: 50,
                    ..ToneRecipe::default()
                },
                ..EditLook::default()
            })
        } else {
            EditAnswer::Unchanged
        }
    }

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not edited here".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }

    fn reset(&self) {}
}

#[test]
fn the_time_of_an_edited_photo_starts_once_its_edit_is_drawn() {
    let gate = Gate::new();
    let held = Arc::clone(&gate);
    let renderer: ToneRenderer = Arc::new(
        move |_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| {
            assert!(held.wait(), "the render gate was never opened");
            Ok(Some(PlatformImage::Opaque(Arc::new(()))))
        },
    );
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.env.vm.set_develop(Arc::new(EditedPhotos("b.jpg")), renderer);
    rig.env.settle();
    rig.run("Start");
    assert_eq!(rig.timer.started(), 1);

    rig.timer.fire(0);
    rig.env.settle_until("b on screen", |env| {
        let presenter = env.vm.presenter();
        !presenter.is_current_photo_loading()
            && presenter
                .current_presented_path()
                .is_some_and(|path| path.ends_with("b.jpg"))
    });
    assert_eq!(rig.timer.started(), 1);

    gate.open();
    rig.env.settle();
    assert_eq!(rig.timer.started(), 2);
}

#[test]
fn two_selected_photos_are_the_show_and_are_selected_again_after_it() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg", "c.jpg"]);
    rig.workspace();
    let epoch = rig.env.vm.folder_load_epoch();
    rig.env.vm.select_photo(&rig.files[2], epoch, SelectKind::Toggle);
    rig.env.settle();
    assert_eq!(rig.env.vm.selected_count(), 2);

    rig.run("Start");
    assert_eq!(rig.env.vm.selected_count(), 0);
    for expected in ["c.jpg", "a.jpg"] {
        rig.tick();
        assert_eq!(rig.current(), expected);
    }
    rig.run("Stop");

    assert_eq!(rig.env.vm.selected_count(), 2);
}

#[test]
fn a_show_from_the_grid_goes_back_to_it() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.workspace();
    rig.env.vm.show_view(WorkspaceView::Grid);
    rig.env.settle();

    rig.run("Start");
    assert_eq!(rig.env.vm.workspace_keys(), WorkspaceKeys::Loupe);
    rig.run("Stop");

    assert_eq!(rig.env.vm.workspace_keys(), WorkspaceKeys::Grid);
}

fn child<'a>(menu: &'a [MenuItemModel], id: &str) -> Option<&'a MenuItemModel> {
    menu.iter()
        .find_map(|item| (item.id == id).then_some(item).or_else(|| child(&item.children, id)))
}

#[test]
fn the_menu_speaks_both_languages_and_the_interval_is_stored() {
    for (vietnamese, start) in [(false, "Start"), (true, "Bắt đầu")] {
        let options = EnvOptions {
            vietnamese,
            ..EnvOptions::default()
        };
        let mut rig = Rig::with(&["a.jpg", "b.jpg"], SlideshowSettings::default(), options);
        let menu = rig.env.vm.feature_menu();
        let item = child(&menu, "Feature.Slideshow.Start").map(|item| item.text.as_str());
        assert_eq!(item, Some(start));

        rig.run("Interval.10");
        rig.run("Start");

        assert_eq!(rig.timer.time(0), Duration::from_secs(10));
        assert_eq!(lock(&rig.store.0).interval, 10);
        let menu = rig.env.vm.feature_menu();
        assert!(child(&menu, "Feature.Slideshow.Stop").is_some());
        assert!(child(&menu, "Feature.Slideshow.Interval.10").is_some_and(|item| item.is_checked));
    }
}

#[test]
fn the_file_fields_are_read_leniently() {
    let value = SlideshowSettings {
        interval: 60,
        repeat: false,
        shuffle: true,
    };
    let mut fields = Map::new();
    value.write_fields(&mut fields);
    assert_eq!(SlideshowSettings::from_fields(&fields), value);

    let mut damaged = Map::new();
    damaged.insert("intervalSeconds".to_owned(), json!(7));
    damaged.insert("repeat".to_owned(), json!("no"));
    assert_eq!(SlideshowSettings::from_fields(&damaged), SlideshowSettings::default());
}

fn editor(id: &str) -> ExternalEditor {
    ExternalEditor {
        id: id.to_owned(),
        name: id.to_owned(),
        path: format!(r"C:\{id}.exe"),
        ..ExternalEditor::default()
    }
}

#[test]
fn choosing_the_default_editor_ends_the_show_and_keeps_the_overlay_on() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    rig.env.update_settings(|settings| {
        settings.external_editors = vec![editor("a"), editor("b")];
        settings.default_external_editor_id = "a".to_owned();
    });
    *lock(&rig.env.dialog.chosen_editor) = Some("b".to_owned());
    rig.run("Start");

    rig.env.vm.choose_default_external_editor();
    rig.env.settle();

    rig.assert_put_back();
    assert_eq!(rig.env.vm.settings().default_external_editor_id, "b");
    assert!(rig.env.store.current().show_info_overlay);
}

#[test]
fn adding_an_editor_ends_the_show() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    *lock(&rig.env.dialog.added_editor) = Some(editor("new"));
    rig.run("Start");

    rig.env.vm.add_external_editor();
    rig.env.settle();

    rig.assert_put_back();
    assert_eq!(rig.env.vm.settings().external_editors.len(), 1);
}

#[test]
fn the_boxes_of_the_collections_end_the_show() {
    let mut rig = Rig::new(&["a.jpg", "b.jpg"]);
    let file = rig.env.root.join("data").join("collections.json");
    let store = CollectionStore::new(Arc::new(PhysicalFileSystem), file);
    rig.env.vm.set_collection_store(Arc::new(store));
    rig.env.settle();
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    for action in [
        CollectionAction::New,
        CollectionAction::Rename("Trip".to_owned()),
        CollectionAction::Delete("Trip".to_owned()),
    ] {
        rig.run("Start");
        assert!(rig.running());
        let epoch = rig.env.vm.folder_load_epoch();
        rig.env.vm.apply_collection_action("", epoch, &action);
        rig.env.settle();
        rig.assert_put_back();
    }
    assert_eq!(lock(&rig.env.dialog.text_prompts).len(), 2);
    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);
}
