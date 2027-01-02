//! Port of `PhotoReview.Shell.Win32/Menus/ContextMenuController.cs` (with `IContextMenuActions`) and `Menus/IPopupMenuHost.cs`: the right-click menu of the viewer.
//! Builds the model with `pr_app::menus::builder::build` from the settings and the state AT OPEN TIME, shows it through a [`PopupMenuHost`] (modal), then runs the command of the chosen id.
//! Differences from C#: no `Task`; commands run synchronously after the menu closed and a failure is `Err` (reported here); `OperationCanceledException` has no Rust twin.

use std::cell::{Cell, RefCell};
use std::error::Error;
use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use pr_app::input::primitives::PointD;
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::RouteState;
use pr_app::menus::builder::{self, MenuBuildError};
use pr_app::menus::collections::{self, CollectionAction, CollectionMenu, CollectionMenuState};
use pr_app::menus::command_menu::{self, CommandMenuState};
use pr_app::menus::edit::{self, EditAction, EditMenu, EditMenuState};
use pr_app::menus::export::{self, ExportMenuAction, ExportMenuState};
use pr_app::menus::keywords::{self, KeywordMenu, KeywordMenuState};
use pr_app::menus::library::{self, LibraryAction, LibraryMenu, LibraryMenuState};
use pr_app::menus::model::{ContextMenuBuildContext, MenuItemModel};
use pr_app::menus::recent::{self, RecentAction, RecentMenu, RecentMenuState};
use pr_app::menus::{rating, workspace, zoom_rules};
use pr_app::viewmodels::main::KeywordTarget;
use pr_core::abstractions::Log;
use pr_core::metadata::{XmpChange, XmpMetadata};
use pr_core::settings::app_settings::AppSettings;

/// C# `ZoomPresetPrefix`: ids `Zoom.Preset.<percent>` (digits only, invariant culture).
pub const ZOOM_PRESET_PREFIX: &str = "Zoom.Preset.";

/// Rust-only: the ids of the entries of the features.
const FEATURE_PREFIX: &str = "Feature.";
/// The entries among them that act on the photo shown when the menu opened.
const FEATURE_FILE_PREFIX: &str = "Feature.File.";

/// What a command can end with: `Err` is reported with the command name and never escapes `show`.
pub type ActionResult = Result<(), Box<dyn Error>>;

/// Rust-only (L6): what the file commands of the menu act on (`MainViewModel::menu_file_target`). Only compared.
pub type MenuFileTarget = (String, Option<String>);

/// C# `IPopupMenuHost` (C-12 host): shows the model modally and returns the chosen id, or `None` when the user dismissed it. `Err` means the menu
/// could not be built or shown (the controller reports it as a menu failure).
pub trait PopupMenuHost {
    /// C# `Show(items, screenPointDip)`: `screen_point_dip` is in DIP of the owner window's DPI.
    fn show(&self, items: &[MenuItemModel], screen_point_dip: PointD) -> Result<Option<String>, Box<dyn Error>>;
}

/// C# `IContextMenuActions`: what the menu needs from the main window. `&self` (the window is re-entered while the menu is modal).
pub trait ContextMenuActions {
    /// C# `Settings`: read again at every open (a change in Settings shows at once).
    fn settings(&self) -> Arc<AppSettings>;
    /// C# `HasImage`.
    fn has_image(&self) -> bool;
    /// Rust-only (L6): the photo a file command chosen now would act on; `None` when that is not certain.
    fn file_target(&self) -> Option<MenuFileTarget>;
    /// Rust-only (L6): a file command was dropped because its photo changed while the menu was open.
    fn report_file_command_not_run(&self);
    /// Rust-only: the menu opened, or it closed and the chosen command has run (`MainViewModel::follow_menu_shown`).
    fn set_menu_open(&self, _open: bool) {}
    /// Rust-only: Basic mode, the menu of the C# app only.
    fn basic_mode(&self) -> bool {
        false
    }
    /// C# `CanCopyPath` (`MainViewModel.CanCopyCurrentFilePath`).
    fn can_copy_path(&self) -> bool;
    /// C# `CanUndo` (always true in the window: an empty history is a no-op).
    fn can_undo(&self) -> bool;
    /// C# `CanOpenInExternalEditor`.
    fn can_open_in_external_editor(&self) -> bool;
    /// C# `IsCompareVisible`.
    fn is_compare_visible(&self) -> bool;
    /// C# `EffectiveZoom`: `None` while Fit.
    fn effective_zoom(&self) -> Option<f64>;
    /// C# `ExecuteAsync(command)` (the key path `ShellInput::execute`): Undo, Recycle, Refresh, OpenFolder, NextFolder, PreviousFolder, FitWidth, FitWidth2, FitHeight.
    fn execute(&self, command: ReviewCommand) -> ActionResult;
    /// C# `FitAsync()` (`ClickZoomFit_Click`).
    fn fit(&self) -> ActionResult;
    /// C# `ZoomToConfiguredLevelAsync()` (`ZoomToLevel_Click`): zoom to `ClickZoomPercent`, level unchanged.
    fn zoom_to_configured_level(&self) -> ActionResult;
    /// C# `ApplyZoomPresetAsync(percent)`.
    fn apply_zoom_preset(&self, percent: i32) -> ActionResult;
    /// C# `CustomZoomAsync()`.
    fn custom_zoom(&self) -> ActionResult;
    /// C# `SetZoomAlsoSetsClickLevel(value)`: write and save.
    fn set_zoom_also_sets_click_level(&self, value: bool);
    /// C# `SetClickZoomPercent(percent)`: write and save, no zoom.
    fn set_click_zoom_percent(&self, percent: i32);
    /// C# `OpenInExternalEditor()` (the DEFAULT editor).
    fn open_in_external_editor(&self) -> ActionResult;
    /// C# `OpenInExternalEditor(string editorId)` (default interface method: `OpenInExternalEditor()`): one entry of the editors submenu.
    fn open_in_external_editor_by_id(&self, _editor_id: &str) -> ActionResult {
        self.open_in_external_editor()
    }
    /// C# `AddExternalEditor()` ("Add more editors..."; default interface method: nothing).
    fn add_external_editor(&self) -> ActionResult {
        Ok(())
    }
    /// C# `ChooseDefaultExternalEditor()` ("Set default editor..."; default interface method: nothing).
    fn choose_default_external_editor(&self) -> ActionResult {
        Ok(())
    }
    /// C# `CopyFileName()`.
    fn copy_file_name(&self) -> ActionResult;
    /// C# `CopyFullPathname()`.
    fn copy_full_pathname(&self) -> ActionResult;
    /// C# `ShowSettings()`.
    fn show_settings(&self) -> ActionResult;
    /// Rust-only (R5b): `MainViewModel::rating_menu_state`; `None` (rating off) adds nothing to the menu.
    fn rating_menu(&self) -> Option<(XmpMetadata, String, String)> {
        None
    }
    /// Rust-only: `MainViewModel::has_metadata_template`; with one the rating submenu offers to apply it.
    fn has_metadata_template(&self) -> bool {
        false
    }
    /// Rust-only (R5b): `MainViewModel::apply_metadata_from_menu` for the photo the menu was opened on.
    fn apply_metadata(&self, _photo: &str, _change: XmpChange) -> ActionResult {
        Ok(())
    }
    /// Rust-only (L6): `MainViewModel::library_menu_state`; `None` adds nothing to the menu.
    fn library_menu(&self) -> Option<LibraryMenuState> {
        None
    }
    /// Rust-only (L6): `MainViewModel::apply_library_action` for the folder the menu was opened on.
    fn apply_library_action(&self, _folder_epoch: i64, _action: &LibraryAction) -> ActionResult {
        Ok(())
    }
    /// Rust-only: `MainViewModel::keyword_menu_state`; `None` adds nothing to the rating submenu.
    fn keyword_menu(&self) -> Option<KeywordMenuState> {
        None
    }
    /// Rust-only: `MainViewModel::set_keyword` for the photo the menu was opened on.
    fn set_keyword(&self, _target: &KeywordTarget, _word: &str, _on: bool) -> ActionResult {
        Ok(())
    }
    /// Rust-only: `MainViewModel::recent_menu_state`; `None` adds nothing to the menu.
    fn recent_menu(&self) -> Option<RecentMenuState> {
        None
    }
    /// Rust-only: `MainViewModel::apply_recent_action`.
    fn apply_recent_action(&self, _action: &RecentAction) -> ActionResult {
        Ok(())
    }
    /// Rust-only (L8): `MainViewModel::collection_menu_state`; `None` adds nothing to the menu.
    fn collection_menu(&self) -> Option<CollectionMenuState> {
        None
    }
    /// Rust-only (L8): `MainViewModel::apply_collection_action` for the photo and folder the menu was opened on.
    fn apply_collection_action(&self, _photo: &str, _folder_epoch: i64, _action: &CollectionAction) -> ActionResult {
        Ok(())
    }
    /// Rust-only (E5): `MainViewModel::edit_menu_state`; `None` adds nothing to the menu.
    fn edit_menu(&self) -> Option<EditMenuState> {
        None
    }
    /// Rust-only (E5): `MainViewModel::apply_edit_action` for the photo and folder the menu was opened on.
    fn apply_edit_action(&self, _photo: &str, _folder_epoch: i64, _action: &EditAction) -> ActionResult {
        Ok(())
    }
    /// Rust-only: `MainViewModel::route_state`; a menu names a key only where the key still does that.
    fn route_state(&self) -> RouteState {
        RouteState::new(false, true)
    }
    /// Rust-only (E6): `MainViewModel::export_menu_state`; `None` adds nothing to the menu.
    fn export_menu(&self) -> Option<ExportMenuState> {
        None
    }
    /// Rust-only (E6): `MainViewModel::apply_export_action`, for every entry but the export itself.
    fn apply_export_action(&self, _action: ExportMenuAction) -> ActionResult {
        Ok(())
    }
    /// Rust-only (E4): `MainViewModel::apply_export_preset`.
    fn apply_export_preset(&self, _name: &str) -> ActionResult {
        Ok(())
    }
    /// Rust-only (workspace plan): `MainViewModel::workspace_menu_language`; `None` (Classic) adds nothing to the menu.
    fn workspace_menu(&self) -> Option<String> {
        None
    }
    /// Rust-only (workspace plan): `MainViewModel::switch_layout`.
    fn switch_layout(&self) -> ActionResult {
        Ok(())
    }
    /// Rust-only: whether auto-advance is on; `None` (default) offers no switch.
    fn auto_advance(&self) -> Option<bool> {
        None
    }
    /// Rust-only: `MainViewModel::toggle_auto_advance`.
    fn toggle_auto_advance(&self) -> ActionResult {
        Ok(())
    }
    /// Rust-only: `MainViewModel::command_menu_state`; `None` adds no "File actions" and "View" submenus.
    fn command_menu(&self) -> Option<CommandMenuState> {
        None
    }
    /// Rust-only: entries of other menus name their keys. Default: off, the C# menu stays as it is.
    fn key_hints(&self) -> bool {
        false
    }
    /// Rust-only: `MainViewModel::before_after_menu_state`; `None` adds no Before/After switch.
    fn before_after(&self) -> Option<bool> {
        None
    }
    /// Rust-only: `MainViewModel::feature_menu`, the "More tools" entries of the features. Default: none.
    fn feature_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }
    /// Rust-only: `MainViewModel::apply_feature` for one entry of [`feature_menu`](Self::feature_menu).
    fn apply_feature(&self, _id: &str) -> ActionResult {
        Ok(())
    }
    /// C# `ReportActionFailed(actionName, exception)`.
    fn report_action_failed(&self, action_name: &str, error: &dyn Error);
    /// C# `ReportMenuFailed(exception)`: `shell-errors.log` + the "Menu error" status line. C# default: `ReportActionFailed("Menu", exception)`.
    fn report_menu_failed(&self, error: &(dyn Error + 'static)) {
        self.report_action_failed("Menu", error);
    }
    /// C# `Tr.MainMenuZoom` (the localized "Zoom", the name of the zoom commands in a failure report).
    fn zoom_action_name(&self) -> String;
}

/// C# `ExternalEditorOpenPrefix`: ids of the editors submenu are `"ExternalEditor.Open." + editor id` (the same text as
/// `pr_app::menus::external_editors::EXTERNAL_EDITOR_OPEN_PREFIX`; a test compares the two).
pub const EXTERNAL_EDITOR_OPEN_PREFIX: &str = "ExternalEditor.Open.";
/// C# `ExternalEditorAddId`.
pub const EXTERNAL_EDITOR_ADD_ID: &str = "ExternalEditor.Add";
/// C# `ExternalEditorSetDefaultId`.
pub const EXTERNAL_EDITOR_SET_DEFAULT_ID: &str = "ExternalEditor.SetDefault";

/// C# `ContextMenuController`.
pub struct ContextMenuController {
    actions: Rc<dyn ContextMenuActions>,
    menu_host: RefCell<Rc<dyn PopupMenuHost>>,
    log: Option<Arc<dyn Log>>,
    is_open: Cell<bool>,
    /// What the file commands of the last built model were offered for.
    file_target: RefCell<Option<MenuFileTarget>>,
    /// The photo the rating submenu of the last built model was made for.
    rating_target: RefCell<Option<String>>,
    /// The "Filter and sort" submenu of the last built model and the folder it was made for.
    library_target: RefCell<Option<(i64, LibraryMenu)>>,
    /// The "Collections" submenu of the last built model, and the photo and folder it was made for.
    collection_target: RefCell<Option<(String, i64, CollectionMenu)>>,
    /// The "Quick edit" submenu of the last built model, and the photo and folder it was made for.
    edit_target: RefCell<Option<(String, i64, EditMenu)>>,
    /// The preset names of the "Export" submenu of the last built model, in the order of its entries.
    export_presets: RefCell<Vec<String>>,
    /// The "Keywords" submenu of the last built model.
    keyword_target: RefCell<Option<KeywordMenu>>,
    /// The "Recent folders" submenu of the last built model.
    recent_target: RefCell<Option<RecentMenu>>,
}

impl ContextMenuController {
    /// C# constructor (`actions` and `menuHost` are never null: unrepresentable).
    pub fn new(
        actions: Rc<dyn ContextMenuActions>,
        menu_host: Rc<dyn PopupMenuHost>,
        log: Option<Arc<dyn Log>>,
    ) -> Self {
        Self {
            actions,
            menu_host: RefCell::new(menu_host),
            log,
            is_open: Cell::new(false),
            file_target: RefCell::new(None),
            rating_target: RefCell::new(None),
            library_target: RefCell::new(None),
            collection_target: RefCell::new(None),
            edit_target: RefCell::new(None),
            export_presets: RefCell::new(Vec::new()),
            keyword_target: RefCell::new(None),
            recent_target: RefCell::new(None),
        }
    }

    /// C# `MenuHost` getter.
    pub fn menu_host(&self) -> Rc<dyn PopupMenuHost> {
        Rc::clone(&self.menu_host.borrow())
    }

    /// C# `MenuHost` setter (tests install a fake that picks an id).
    pub fn set_menu_host(&self, host: Rc<dyn PopupMenuHost>) {
        *self.menu_host.borrow_mut() = host;
    }

    /// C# `IsOpen`: true while the modal menu is open; opening again is ignored.
    pub fn is_open(&self) -> bool {
        self.is_open.get()
    }

    /// C# `BuildModel()`: `ContextMenuBuildContext { settings, has_image, can_undo, is_fit: effective_zoom.is_none(), effective_zoom,
    /// can_open_in_external_editor, can_copy_path, is_compare_visible }` through `menus::builder::build`.
    pub fn build_model(&self) -> Result<Vec<MenuItemModel>, MenuBuildError> {
        let settings = self.actions.settings();
        let effective_zoom = self.actions.effective_zoom();
        let context = ContextMenuBuildContext {
            settings: &settings,
            has_image: self.actions.has_image(),
            can_undo: self.actions.can_undo(),
            is_fit: effective_zoom.is_none(),
            effective_zoom,
            can_open_in_external_editor: self.actions.can_open_in_external_editor(),
            can_copy_path: self.actions.can_copy_path(),
            is_compare_visible: self.actions.is_compare_visible(),
        };
        let mut items = builder::build(&context)?;
        let route = self.actions.route_state();
        rating::drop_taken_zoom_keys(&mut items, &settings, route);
        // Read before the menu shows: the one the user sees under the pointer.
        let file_target = self.actions.file_target();
        *self.file_target.borrow_mut() = file_target;
        if self.actions.basic_mode() {
            // No entry of a later menu can be chosen: forget what the last one was made for.
            *self.rating_target.borrow_mut() = None;
            *self.library_target.borrow_mut() = None;
            *self.collection_target.borrow_mut() = None;
            *self.edit_target.borrow_mut() = None;
            self.export_presets.borrow_mut().clear();
            *self.keyword_target.borrow_mut() = None;
            *self.recent_target.borrow_mut() = None;
            return Ok(items);
        }
        let rating_menu = self.actions.rating_menu();
        *self.keyword_target.borrow_mut() = None;
        if let Some((values, language, _)) = &rating_menu {
            let mut entries = rating::entries(values, language, &settings, route);
            if self.actions.has_metadata_template() {
                rating::add_template_entry(&mut entries, language);
            }
            if let Some(on) = self.actions.auto_advance() {
                rating::add_auto_advance_entry(&mut entries, language, on);
            }
            *self.keyword_target.borrow_mut() = self
                .actions
                .keyword_menu()
                .map(|state| keywords::add_to(&mut entries, &state));
            items.extend(entries);
        }
        *self.rating_target.borrow_mut() = rating_menu.map(|(_, _, photo)| photo);
        let library_menu = self.actions.library_menu().map(|state| {
            let menu = library::entries(&state);
            items.extend(menu.items.iter().cloned());
            (state.folder_epoch, menu)
        });
        *self.library_target.borrow_mut() = library_menu;
        let collection_menu = self.actions.collection_menu().map(|state| {
            let menu = collections::entries(&state, &settings, route);
            items.extend(menu.items.iter().cloned());
            (state.photo, state.folder_epoch, menu)
        });
        *self.collection_target.borrow_mut() = collection_menu;
        let edit_menu = self.actions.edit_menu().map(|state| {
            let mut menu = edit::entries(&state, &settings, route);
            if let Some(before) = self.actions.before_after() {
                edit::add_before_after(&mut menu, &state.language, before);
            }
            items.extend(menu.items.iter().cloned());
            (state.photo, state.folder_epoch, menu)
        });
        *self.edit_target.borrow_mut() = edit_menu;
        let export_menu = self.actions.export_menu();
        *self.export_presets.borrow_mut() = export_menu
            .iter()
            .flat_map(|state| state.presets.iter().map(|preset| preset.name.clone()))
            .collect();
        if let Some(state) = export_menu {
            items.extend(export::entries(&state, &settings, route));
        }
        let recent_menu = self.actions.recent_menu().map(|state| {
            let menu = recent::entries(&state);
            items.extend(menu.items.iter().cloned());
            menu
        });
        *self.recent_target.borrow_mut() = recent_menu;
        if let Some(language) = self.actions.workspace_menu() {
            items.extend(workspace::entries(&language));
        }
        items.extend(self.actions.feature_menu());
        if let Some(state) = self.actions.command_menu() {
            items.extend(command_menu::entries(&state, &settings, route));
        }
        if self.actions.key_hints() {
            command_menu::add_key_hints(&mut items, &settings, route);
        }
        Ok(items)
    }

    /// C# `ShowAsync(screenPointDip)`: already open: nothing. Else `is_open = true`; build and (when not empty) show; a build or host error clears the
    /// choice and goes to `report_menu_failed`; `is_open = false` in every case; THEN the command of the chosen id runs, guarded, with the menu closed.
    /// No `RefCell` borrow is held while the host runs.
    /// Rust-only (L6): a file command is dropped when [`ContextMenuActions::file_target`] is no longer what it was at open.
    pub fn show(&self, screen_point_dip: PointD) {
        if self.is_open.get() {
            return;
        }
        // Lives past the command: what waits for the menu must not come in before the command found its photo.
        let _shown = ShownGuard::new(&*self.actions);
        let chosen = {
            // The flag is cleared on every exit of this block (C# `finally`), a panic of the host included.
            let _open = OpenGuard::set(&self.is_open);
            match self.build_model() {
                Ok(items) if items.is_empty() => None,
                Ok(items) => {
                    // Cloned out of the `RefCell` first: the modal host re-enters the window procedure.
                    let host = self.menu_host();
                    match host.show(&items, screen_point_dip) {
                        Ok(chosen) => chosen,
                        Err(error) => {
                            self.actions.report_menu_failed(&*error);
                            None
                        }
                    }
                }
                Err(error) => {
                    self.actions.report_menu_failed(&error);
                    None
                }
            }
        };
        if let Some(id) = chosen {
            if acts_on_a_file(&id) && !self.is_same_file_target() {
                self.actions.report_file_command_not_run();
                return;
            }
            self.guarded(&id, || self.execute(&id));
        }
    }

    /// Messages run while the menu is modal, so a waiting filter or a folder change can put another photo on screen.
    fn is_same_file_target(&self) -> bool {
        // Cloned out first: the action re-enters the window.
        let at_open = self.file_target.borrow().clone();
        at_open.is_some() && self.actions.file_target() == at_open
    }

    /// C# `ExecuteAsync(id)`: the command of a model id (names as in `ContextMenuModelBuilder`). Unknown ids and separators do nothing (`Ok`).
    /// Commands marked guarded in the C# switch report their own failure (`report_action_failed(zoom_action_name, error)`) and return `Ok`.
    pub fn execute(&self, id: &str) -> ActionResult {
        let actions = &*self.actions;
        if id.starts_with(FEATURE_PREFIX) {
            return self.run(|| actions.apply_feature(id));
        }
        // Cloned out first: the action re-enters the window.
        let library = self
            .library_target
            .borrow()
            .as_ref()
            .and_then(|(epoch, menu)| menu.action(id).map(|action| (*epoch, action.clone())));
        if let Some((epoch, action)) = library {
            return self.run(|| actions.apply_library_action(epoch, &action));
        }
        let collection = self
            .collection_target
            .borrow()
            .as_ref()
            .and_then(|(photo, epoch, menu)| menu.action(id).map(|action| (photo.clone(), *epoch, action.clone())));
        if let Some((photo, epoch, action)) = collection {
            return self.run(|| actions.apply_collection_action(&photo, epoch, &action));
        }
        let edit = self
            .edit_target
            .borrow()
            .as_ref()
            .and_then(|(photo, epoch, menu)| menu.action(id).map(|action| (photo.clone(), *epoch, action.clone())));
        if let Some((photo, epoch, action)) = edit {
            return self.run(|| actions.apply_edit_action(&photo, epoch, &action));
        }
        let keyword = self.keyword_target.borrow().as_ref().and_then(|menu| {
            menu.action(id)
                .map(|(word, on)| (menu.target.clone(), word.to_owned(), on))
        });
        if let Some((target, word, on)) = keyword {
            return self.run(|| actions.set_keyword(&target, &word, on));
        }
        let recent = self
            .recent_target
            .borrow()
            .as_ref()
            .and_then(|menu| menu.action(id).cloned());
        if let Some(action) = recent {
            return self.run(|| actions.apply_recent_action(&action));
        }
        // Cloned out first: the action re-enters the window.
        let preset = export::preset_index(id).and_then(|index| self.export_presets.borrow().get(index).cloned());
        if let Some(name) = preset {
            return self.run(|| actions.apply_export_preset(&name));
        }
        if let Some(command) = command_menu::command_of(id) {
            return actions.execute(command);
        }
        if id == rating::AUTO_ADVANCE_ID {
            return self.run(|| actions.toggle_auto_advance());
        }
        if let Some(action) = export::action(id) {
            return match action {
                ExportMenuAction::Run => actions.execute(ReviewCommand::EXPORT_JPEG),
                other => self.run(|| actions.apply_export_action(other)),
            };
        }
        match id {
            "Undo" => actions.execute(ReviewCommand::UNDO),
            "MoveToRecycleBin" => actions.execute(ReviewCommand::RECYCLE),
            rating::ADD_KEYWORDS_ID => actions.execute(ReviewCommand::ADD_KEYWORDS),
            rating::APPLY_TEMPLATE_ID => actions.execute(ReviewCommand::APPLY_METADATA_TEMPLATE),
            "Fit" => actions.fit(),
            "ZoomToLevel" => self.guard_zoom(|| actions.zoom_to_configured_level()),
            "ZoomFitWidth" => self.guard_zoom(|| actions.execute(ReviewCommand::FIT_WIDTH)),
            "ZoomFitWidth2" => self.guard_zoom(|| actions.execute(ReviewCommand::FIT_WIDTH2)),
            "ZoomFitHeight" => self.guard_zoom(|| actions.execute(ReviewCommand::FIT_HEIGHT)),
            "Refresh" => actions.execute(ReviewCommand::REFRESH),
            "OpenFolder" => actions.execute(ReviewCommand::OPEN_FOLDER),
            "NextFolder" => actions.execute(ReviewCommand::NEXT_FOLDER),
            "PreviousFolder" => actions.execute(ReviewCommand::PREVIOUS_FOLDER),
            "ExternalEditor" => self.run(|| actions.open_in_external_editor()),
            "RenameFile" => actions.execute(ReviewCommand::RENAME_FILE),
            "CopyFileName" => self.run(|| actions.copy_file_name()),
            "CopyFullPath" => self.run(|| actions.copy_full_pathname()),
            "Settings" => self.run(|| actions.show_settings()),
            workspace::CLASSIC_ID => self.run(|| actions.switch_layout()),
            EXTERNAL_EDITOR_ADD_ID => self.run(|| actions.add_external_editor()),
            EXTERNAL_EDITOR_SET_DEFAULT_ID => self.run(|| actions.choose_default_external_editor()),
            _ if id.starts_with(EXTERNAL_EDITOR_OPEN_PREFIX) => self.run(|| {
                actions.open_in_external_editor_by_id(id.strip_prefix(EXTERNAL_EDITOR_OPEN_PREFIX).unwrap_or_default())
            }),
            "Zoom.Custom" => self.guard_zoom(|| actions.custom_zoom()),
            "Zoom.AlsoSetClickLevel" => {
                let current = actions.settings().set_zoom_also_sets_click_level;
                actions.set_zoom_also_sets_click_level(!current);
                Ok(())
            }
            "Zoom.SetCurrentAsClickLevel" => {
                if let Some(percent) = zoom_rules::calculate_click_level_from_effective_zoom(actions.effective_zoom()) {
                    actions.set_click_zoom_percent(percent);
                }
                Ok(())
            }
            _ => match (try_parse_preset(id), rating::change_of(id)) {
                (Some(percent), _) => self.guard_zoom(|| actions.apply_zoom_preset(percent)),
                (None, Some(change)) => {
                    // Cloned out first: the action re-enters the window.
                    let target = self.rating_target.borrow().clone();
                    match target {
                        Some(photo) => self.run(|| actions.apply_metadata(&photo, change)),
                        None => Ok(()),
                    }
                }
                (None, None) => Ok(()),
            },
        }
    }

    /// C# `GuardedAsync(actionName, action)`: a failure goes to the log and to `report_action_failed`; it never escapes.
    fn guarded(&self, action_name: &str, action: impl FnOnce() -> ActionResult) {
        if let Err(error) = action() {
            if let Some(log) = &self.log {
                log.error(&format!("Context menu command {action_name} failed"), Some(&*error));
            }
            self.actions.report_action_failed(action_name, &*error);
        }
    }

    /// A command guarded with the localized name of the zoom commands (`Tr.MainMenuZoom`), read at call time.
    fn guard_zoom(&self, action: impl FnOnce() -> ActionResult) -> ActionResult {
        self.guarded(&self.actions.zoom_action_name(), action);
        Ok(())
    }

    /// C# `Run(action)`: guarded with the EMPTY action name.
    fn run(&self, action: impl FnOnce() -> ActionResult) -> ActionResult {
        self.guarded("", action);
        Ok(())
    }
}

/// The ids whose command takes the current photo as its file.
fn acts_on_a_file(id: &str) -> bool {
    matches!(
        id,
        "MoveToRecycleBin"
            | "RenameFile"
            | "CopyFileName"
            | "CopyFullPath"
            | "ExternalEditor"
            | export::RUN_ID
            | export::OPTIONS_ID
            | export::SHOW_ID
            | rating::ADD_KEYWORDS_ID
            | rating::APPLY_TEMPLATE_ID
    ) || id.starts_with(EXTERNAL_EDITOR_OPEN_PREFIX)
        || id.starts_with(FEATURE_FILE_PREFIX)
        || id.starts_with(command_menu::FILE_PREFIX)
}

/// Tells the actions that the menu is up, and again when dropped.
struct ShownGuard<'a>(&'a dyn ContextMenuActions);

impl<'a> ShownGuard<'a> {
    fn new(actions: &'a dyn ContextMenuActions) -> Self {
        actions.set_menu_open(true);
        Self(actions)
    }
}

impl Drop for ShownGuard<'_> {
    fn drop(&mut self) {
        self.0.set_menu_open(false);
    }
}

/// Sets the open flag and clears it again when dropped (C# `try`/`finally`).
struct OpenGuard<'a>(&'a Cell<bool>);

impl<'a> OpenGuard<'a> {
    fn set(flag: &'a Cell<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}

impl Drop for OpenGuard<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl fmt::Debug for ContextMenuController {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextMenuController")
            .field("is_open", &self.is_open.get())
            .finish_non_exhaustive()
    }
}

/// C# `TryParsePreset(id, out percent)`: `Zoom.Preset.` followed by digits only (`NumberStyles.None`, invariant); no sign, no space, no overflow.
pub fn try_parse_preset(id: &str) -> Option<i32> {
    let digits = id.strip_prefix(ZOOM_PRESET_PREFIX)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<i32>().ok()
}
