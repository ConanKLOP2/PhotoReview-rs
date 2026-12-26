//! The correction by the lens database in the window: its switch in the "Lens corrections" panel, the lookups and what
//! reaches the renderer. Rust-only. Fake edit source, renderer and EXIF reader over a hand-written database.

use crate::support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::lens_lookup::{LensAnswers, LensFound, LensRefusal};
use pr_app::localization::batch_edit_texts;
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::panels::lens::DatabaseSwitch;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_core::edit::recipe::{EditRecipe, LensRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use support::lens_fixture::{Exif, backend};
use support::main_env::MainEnv;
use support::preview_fakes::lock;

/// The recipes by file name.
#[derive(Default)]
struct Store {
    recipes: Mutex<HashMap<String, EditRecipe>>,
}

impl Store {
    fn recipe(&self, photo: &str) -> EditRecipe {
        lock(&self.recipes)
            .get(&MainEnv::leaf(photo))
            .cloned()
            .unwrap_or_default()
    }
}

impl EditSource for Store {
    fn lookup(&self, photo: &str) -> EditAnswer {
        let look = EditLook::of(&self.recipe(photo));
        if look.is_neutral() {
            EditAnswer::Unchanged
        } else {
            EditAnswer::Edit(look)
        }
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.recipe(photo),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    exif: Arc<Exif>,
}

impl Rig {
    /// The photo `name`, open in the workspace layout with `stored` as its recipe. The renderer answers with the look
    /// it was given.
    fn open(name: &str, stored: EditRecipe) -> Self {
        Self::open_with(&[name], stored, false)
    }

    /// The first of `names`, open; with `unreadable` its first EXIF read fails.
    fn open_with(names: &[&str], stored: EditRecipe, unreadable: bool) -> Self {
        let mut env = MainEnv::new();
        let store = Arc::new(Store::default());
        lock(&store.recipes).insert(names[0].to_owned(), stored);
        let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
            Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
        });
        env.vm.set_develop(store as Arc<dyn EditSource>, renderer);
        let exif = Arc::new(Exif::default());
        env.vm.set_lens_database(backend(env.root.path(), &exif));
        env.vm
            .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
        env.vm.set_workspace_store(
            Arc::new(NoWorkspaceFile),
            WorkspaceSettings {
                layout: LayoutChoice::Workspace,
                ..WorkspaceSettings::default()
            },
        );
        let (folder, _) = env.images("album", names);
        if unreadable {
            exif.fail_next();
        }
        env.open(&folder);
        let mut rig = Self { env, exif };
        rig.settle();
        rig
    }

    fn settle(&mut self) {
        self.env.settle();
        self.env.settle_until("the edit renders", |env| {
            !env.vm.presenter().is_developing() && env.vm.is_idle()
        });
    }

    fn edit_mode(&mut self) {
        self.env.vm.toggle_edit_mode();
        self.settle();
    }

    fn show_panel(&mut self) {
        self.env.vm.want_panels(&[PanelKind::Lens]);
        self.settle();
    }

    fn toggle(&mut self) {
        let photo = self.env.vm.edit_photo().expect("edit mode").to_owned();
        let folder = self.env.vm.workspace_revisions().folder;
        self.env.vm.lens_database_toggle(&photo, folder);
        self.settle();
    }

    fn switch(&self) -> DatabaseSwitch {
        match panels::read(PanelKind::Lens, &self.env.vm, &ShellSnapshot::default()) {
            PanelSnapshot::Lens(snapshot) => snapshot.database.expect("a switch"),
            other => panic!("not the lens panel: {other:?}"),
        }
    }

    fn asked(&self) -> i8 {
        self.env.vm.edit_recipe().expect("a recipe").lens.database
    }

    /// The look the picture on screen was rendered with; `None` for the unedited photo.
    fn shown(&self) -> Option<EditLook> {
        match self.env.vm.current_image() {
            Some(PlatformImage::Opaque(shown)) => shown.downcast_ref::<EditLook>().cloned(),
            _ => None,
        }
    }
}

fn with_the_switch_on() -> EditRecipe {
    EditRecipe {
        lens: LensRecipe {
            database: 1,
            ..LensRecipe::default()
        },
        ..EditRecipe::default()
    }
}

#[test]
fn a_photo_with_the_switch_off_is_not_read_until_the_panel_is_on_screen() {
    let mut rig = Rig::open(
        "a.jpg",
        EditRecipe {
            exposure: 40,
            ..EditRecipe::default()
        },
    );
    rig.edit_mode();

    assert_eq!(rig.exif.take(), Vec::<String>::new());
    assert_eq!(rig.shown().expect("rendered").database, None);

    rig.show_panel();
    rig.show_panel();

    assert_eq!(rig.exif.take(), ["a.jpg"]);
    let switch = rig.switch();
    assert_eq!((switch.on, switch.enabled), (false, true));
    assert_eq!(switch.line, "Lens: Acme 50mm f/2");
    assert_eq!(
        switch.note.as_deref(),
        Some("The camera may already have corrected this picture.")
    );
    assert_eq!(rig.shown().expect("rendered").database, None);
}

#[test]
fn the_switch_corrects_the_photo_in_one_step_and_reads_it_once() {
    let mut rig = Rig::open("a.jpg", EditRecipe::default());
    rig.edit_mode();
    rig.show_panel();

    rig.toggle();

    assert_eq!(rig.asked(), 1);
    assert!(rig.switch().on);
    assert!(rig.shown().expect("rendered").database_profile().is_some());
    let (states, at) = rig.env.vm.edit_history().expect("steps");
    assert_eq!((states.len(), at), (2, 1));
    assert_eq!(rig.exif.take(), ["a.jpg"]);

    rig.toggle();

    assert_eq!(rig.asked(), 0);
    assert!(rig.shown().is_none_or(|look| look.database.is_none()));
}

#[test]
fn a_photo_without_a_match_says_why_and_takes_no_click() {
    let mut rig = Rig::open("x.jpg", EditRecipe::default());
    rig.edit_mode();
    rig.show_panel();

    let switch = rig.switch();
    assert_eq!((switch.on, switch.enabled), (false, false));
    assert_eq!(switch.line, "The lens is not in the data.");
    assert_eq!(switch.note, None);

    rig.toggle();

    assert_eq!(rig.asked(), 0);
}

#[test]
fn a_switch_that_is_on_can_be_turned_off_without_a_match() {
    let mut rig = Rig::open("x.jpg", with_the_switch_on());
    rig.edit_mode();
    rig.show_panel();
    let switch = rig.switch();
    assert_eq!((switch.on, switch.enabled), (true, true));

    rig.toggle();

    assert_eq!(rig.asked(), 0);
}

#[test]
fn a_stored_switch_is_answered_without_the_panel_and_places_the_neutral_picker() {
    let mut rig = Rig::open("a.jpg", with_the_switch_on());

    assert!(rig.shown().expect("rendered").database_profile().is_some());
    assert_eq!(rig.exif.take(), ["a.jpg"]);

    rig.edit_mode();
    let photo = rig.env.vm.edit_photo().expect("edit mode").to_owned();
    let folder = rig.env.vm.workspace_revisions().folder;
    rig.env.vm.toggle_neutral_pick(&photo, folder);
    rig.settle();

    let (look, _) = rig.env.vm.neutral_frame().expect("a frame");
    assert!(look.database_profile().is_some());
}

#[test]
fn paste_lens_correction_carries_the_switch() {
    let mut rig = Rig::open("a.jpg", with_the_switch_on());
    rig.edit_mode();
    let choose = |rig: &mut Rig, action: &EditAction| {
        let state = rig.env.vm.edit_menu_state().expect("a quick edit menu");
        rig.env.vm.apply_edit_action(&state.photo, state.folder_epoch, action);
        rig.settle();
    };
    choose(&mut rig, &EditAction::Copy);
    rig.show_panel();
    rig.toggle();
    assert_eq!(rig.asked(), 0);

    choose(&mut rig, &EditAction::PasteLens);

    assert_eq!(rig.asked(), 1);
}

#[test]
fn paste_lens_correction_says_that_a_photo_without_a_profile_cannot_be_exported() {
    for (name, noted) in [("x.jpg", true), ("a.jpg", false)] {
        let mut rig = Rig::open(name, with_the_switch_on());
        rig.edit_mode();
        rig.show_panel();

        for action in [EditAction::Copy, EditAction::PasteLens] {
            let state = rig.env.vm.edit_menu_state().expect("a quick edit menu");
            rig.env.vm.apply_edit_action(&state.photo, state.folder_epoch, &action);
            rig.settle();
        }

        let note = batch_edit_texts::lens_database_note("en");
        assert_eq!(
            rig.env.vm.status_text() == note,
            noted,
            "{name}: {}",
            rig.env.vm.status_text()
        );
    }
}

#[test]
fn a_failed_read_is_not_kept_as_the_answer() {
    let env = MainEnv::new();
    let exif = Arc::new(Exif::default());
    let answers = LensAnswers::new(backend(env.root.path(), &exif));
    exif.fail_next();

    let refused = LensFound::Refused(LensRefusal::Unreadable);
    assert_eq!(answers.find("a.jpg", "a"), refused);
    assert_eq!(answers.known("a"), Some(refused));
    assert!(answers.find("a.jpg", "a").profile().is_some());
    assert!(answers.known("a").expect("kept").profile().is_some());
    assert_eq!(exif.take(), ["a.jpg", "a.jpg"]);
}

#[test]
fn the_panel_asks_again_about_an_unreadable_photo_only_after_it_was_closed() {
    let mut rig = Rig::open("a.jpg", EditRecipe::default());
    rig.edit_mode();
    rig.exif.fail_next();

    rig.show_panel();
    rig.show_panel();

    assert_eq!(rig.exif.take(), ["a.jpg"]);
    assert_eq!(rig.switch().line, "The photo could not be read.");
    assert!(!rig.switch().enabled);

    rig.env.vm.want_panels(&[]);
    rig.show_panel();

    assert_eq!(rig.exif.take(), ["a.jpg"]);
    assert!(rig.switch().enabled);
}

#[test]
fn a_pasted_database_switch_turns_the_file_profile_off() {
    let mut stored = with_the_switch_on();
    stored.raw.profile = 1;
    let mut rig = Rig::open("a.jpg", stored);
    rig.edit_mode();

    for action in [EditAction::Copy, EditAction::PasteLens] {
        let state = rig.env.vm.edit_menu_state().expect("a quick edit menu");
        rig.env.vm.apply_edit_action(&state.photo, state.folder_epoch, &action);
        rig.settle();
    }

    let recipe = rig.env.vm.edit_recipe().expect("a recipe");
    assert_eq!((recipe.lens.database, recipe.raw.profile), (1, 0));
}

#[test]
fn an_answer_is_kept_until_the_file_is_forgotten_and_follows_a_rename() {
    let env = MainEnv::new();
    let exif = Arc::new(Exif::default());
    let answers = LensAnswers::new(backend(env.root.path(), &exif));
    let path = env.root.join("a.jpg");
    std::fs::write(&path, "x").expect("write");
    let path = path.to_str().expect("utf-8");
    let key = ignore_case_key(path);

    assert_eq!(answers.known(&key), None);
    let found = answers.find(path, &key);
    assert!(found.profile().is_some());
    assert_eq!(answers.find(path, &key), found);
    assert_eq!(exif.take(), ["a.jpg"]);

    // Another size: the file is read again.
    std::fs::write(path, "longer").expect("write");
    answers.find(path, &key);
    assert_eq!(exif.take(), ["a.jpg"]);

    let moved = HashMap::from([(key.clone(), ("new".to_owned(), "new"))]);
    answers.rename(&moved);
    assert_eq!((answers.known(&key), answers.known("new")), (None, Some(found)));
    answers.forget("new");
    assert_eq!(answers.known("new"), None);
}

#[test]
fn reads_of_many_other_photos_keep_the_answer_of_the_first() {
    let env = MainEnv::new();
    let exif = Arc::new(Exif::default());
    let answers = LensAnswers::new(backend(env.root.path(), &exif));
    let first = answers.find("a.jpg", "a");
    assert!(first.profile().is_some());

    for other in 0..300 {
        answers.find(&format!("p{other}.jpg"), &format!("p{other}"));
    }

    assert_eq!(answers.known("a"), Some(first));
}

#[test]
fn a_missing_data_folder_says_so() {
    let env = MainEnv::new();
    let exif = Arc::new(Exif::default());
    let mut lens = backend(env.root.path(), &exif);
    lens.store = Arc::new(pr_core::lens::LensStore::new(env.root.join("nothing")));

    let found = LensAnswers::new(lens).read("a.jpg.tif", None);

    assert_eq!(found, LensFound::Refused(LensRefusal::NotInstalled));
}

#[test]
fn a_picture_rendered_while_the_photo_could_not_be_read_is_rendered_again_when_it_is_shown_again() {
    let mut rig = Rig::open_with(&["a.jpg", "b.jpg"], with_the_switch_on(), true);
    assert_eq!(rig.shown().expect("rendered").database, None);
    assert_eq!(rig.exif.take(), ["a.jpg"]);

    rig.env.vm.next();
    rig.settle();
    rig.env.vm.previous();
    rig.settle();

    assert!(rig.shown().expect("rendered").database_profile().is_some());
    assert_eq!(rig.exif.take(), ["a.jpg"]);
}

#[test]
fn a_read_by_the_panel_renders_the_picture_again() {
    let mut rig = Rig::open_with(&["a.jpg"], with_the_switch_on(), true);
    assert_eq!(rig.shown().expect("rendered").database, None);
    rig.edit_mode();

    rig.show_panel();

    assert_eq!(rig.switch().line, "Lens: Acme 50mm f/2");
    assert!(rig.shown().expect("rendered").database_profile().is_some());
}
