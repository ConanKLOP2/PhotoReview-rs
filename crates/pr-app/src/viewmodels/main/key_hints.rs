//! Rust-only, no C# counterpart: what the keyboard and the last command say. The note behind the status line (what the
//! last key did, the end of the folder), the hover texts that name keys, the list of the keys (F1) and the state of the
//! command menus.

use pr_core::metadata::{Flag, Label, XmpChange};
use pr_core::settings::app_settings::AppSettings;
use pr_core::text::dotnet_path::get_file_name;

use super::state::{ChangeSet, MainProperty, MainViewModel};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::{PanelToggle, ReviewCommand, ReviewCommandType};
use crate::input::shortcut_router::{RouteState, ShortcutRouter};
use crate::localization::cull_texts::{self, HelpGroup};
use crate::localization::feature_texts::{FeatureText, text_for};
use crate::menus::builder::display_key_name;
use crate::menus::command_menu::CommandMenuState;
use crate::services::shortcut_key_name::try_parse;
use crate::workspace::frame::{self, FrameAction};
use crate::workspace::layout::{WorkspaceModule, WorkspaceView};
use crate::workspace::scene::WidgetId;

/// The hover texts of the toolbar that name a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolbarTips {
    pub open_folder: String,
    pub fit: String,
}

/// The highest `KeyId` value.
const LAST_KEY: i32 = 172;

/// The name of a key as a person reads it on the keyboard.
fn key_label(key: KeyId) -> String {
    match key {
        KeyId::OEM5 | KeyId::OEM102 => "\\".to_owned(),
        KeyId::OEM_OPEN_BRACKETS => "[".to_owned(),
        KeyId::OEM_CLOSE_BRACKETS => "]".to_owned(),
        KeyId::OEM2 => "/".to_owned(),
        _ => display_key_name(key.name()),
    }
}

/// The configured key `name`, as it is shown, when pressing it with `modifiers` does `command` now.
pub(crate) fn routed_key(
    router: &ShortcutRouter,
    name: &str,
    modifiers: KeyModifiers,
    state: RouteState,
    command: ReviewCommand,
) -> Option<String> {
    let key = try_parse(Some(name))?;
    (router.try_resolve(key, KeyId::NONE, modifiers, state) == Some(command)).then(|| key_label(key))
}

impl MainViewModel {
    /// Adds `text` behind the status line, until the next presentation or event text.
    pub(super) fn add_action_note(&mut self, text: &str) -> ChangeSet {
        if self.action_note.0 != self.folder_load_epoch {
            self.action_note = (self.folder_load_epoch, String::new());
        }
        if !self.action_note.1.is_empty() {
            self.action_note.1.push_str(" · ");
        }
        self.action_note.1.push_str(text);
        ChangeSet::of(MainProperty::StatusText)
    }

    /// "5 stars: IMG_1.jpg" for a change of the photo on screen; `None` for what no rating key sets.
    pub(super) fn rating_note(&self, change: &XmpChange) -> Option<String> {
        let value = match change {
            XmpChange::Rating(rating) if rating.stars() == 0 => FeatureText::NoRating,
            XmpChange::Rating(rating) => FeatureText::Stars(rating.stars()),
            XmpChange::Flag(Flag::Picked) => FeatureText::Picked,
            XmpChange::Flag(Flag::Rejected) => FeatureText::Rejected,
            XmpChange::Flag(Flag::Unflagged) => FeatureText::Unflagged,
            XmpChange::Label(Some(Label::Red)) => FeatureText::Red,
            XmpChange::Label(Some(Label::Yellow)) => FeatureText::Yellow,
            XmpChange::Label(Some(Label::Green)) => FeatureText::Green,
            XmpChange::Label(Some(Label::Blue)) => FeatureText::Blue,
            XmpChange::Label(None) => FeatureText::NoLabel,
            XmpChange::Label(Some(Label::Custom(_))) | XmpChange::Keywords(_) | XmpChange::Text(_) => return None,
        };
        let photo = self.action_source()?;
        let value = text_for(&self.language(), value);
        Some(format!("{value}: {}", get_file_name(&photo)))
    }

    /// A step that stayed: this is the first or the last photo.
    pub(super) fn note_folder_end(&mut self, backwards: bool) -> ChangeSet {
        let code = self.language();
        let text = if backwards {
            cull_texts::first_photo(&code)
        } else {
            let next_folder = (!self.is_list_view())
                .then(|| {
                    let settings = self.settings();
                    let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
                    routed_key(
                        &router,
                        &settings.shortcuts.next_folder,
                        KeyModifiers::NONE,
                        self.route_state(),
                        ReviewCommand::NEXT_FOLDER,
                    )
                })
                .flatten();
            cull_texts::last_photo(&code, next_folder.as_deref())
        };
        self.add_action_note(&text)
    }

    /// The fixed keys of the application: the list of the keys, or Settings.
    pub fn apply_app_key(&mut self, command: ReviewCommand) -> ChangeSet {
        if self.is_closed || self.basic_mode() || command.kind != ReviewCommandType::AppKey {
            return ChangeSet::default();
        }
        if command == ReviewCommand::SHOW_SETTINGS {
            return self.show_settings();
        }
        let title = cull_texts::shortcuts_title(&self.language());
        let text = self.shortcut_help_text();
        self.dialog_service.show_message(&title, &text);
        ChangeSet::default()
    }

    /// The keys that do something now, asked from the router, as a text with one paragraph per group.
    pub fn shortcut_help_text(&self) -> String {
        let code = self.language();
        let settings = self.settings();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        // The feature keys (second screen, stacks, video) are routed apart from the rest.
        let state = RouteState {
            features: self.feature_keys(),
            ..self.route_state()
        };
        let mut rows: Vec<(HelpGroup, String, Vec<String>)> = Vec::new();
        for (group, label, key) in help_keys(&router, &settings, state, &code) {
            match rows.iter_mut().find(|row| row.0 == group && row.1 == label) {
                Some(row) => row.2.push(key),
                None => rows.push((group, label, vec![key])),
            }
        }
        rows.sort_by_key(|row| row.0);
        let mut text = String::new();
        let mut shown = None;
        for (group, label, keys) in rows {
            if shown == Some(group) {
                text.push_str(" · ");
            } else {
                if shown.is_some() {
                    text.push_str("\n\n");
                }
                text.push_str(&group.title(&code));
                text.push('\n');
                shown = Some(group);
            }
            text.push_str(&format!("{}: {label}", keys.join(", ")));
        }
        text.push_str("\n\n");
        text.push_str(&cull_texts::shift_note(&code));
        text
    }

    /// Whether Ctrl and the configured Undo key undo a file operation now; in an edit they undo an edit step.
    pub(super) fn undo_key_reverts_files(&self) -> bool {
        let settings = self.settings();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        try_parse(Some(&settings.shortcuts.undo)).is_some_and(|key| {
            router.try_resolve(key, KeyId::NONE, KeyModifiers::CONTROL, self.route_state()) == Some(ReviewCommand::UNDO)
        })
    }

    /// What the "File actions" and "View" menus are built from; `None` in Basic mode.
    pub fn command_menu_state(&self) -> Option<CommandMenuState> {
        if self.is_closed || self.basic_mode() {
            return None;
        }
        Some(CommandMenuState {
            language: self.language(),
            has_photo: self.has_images(),
            compare: self.multi_view_visible(),
            fullscreen: self.viewer.borrow().is_fullscreen(),
        })
    }

    /// For the Before/After entry of the Classic quick edit: whether the unedited photo shows; `None` where the entry
    /// is not offered.
    pub fn before_after_menu_state(&self) -> Option<bool> {
        (self.is_edit_mode() && !self.workspace_layout_on()).then(|| self.is_before_shown())
    }

    /// The hover texts of the toolbar with the keys that work now.
    pub fn toolbar_tips(&self) -> ToolbarTips {
        let code = self.language();
        let settings = self.settings();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let state = self.route_state();
        let open = self.with_ctx(|ctx| ctx.texts.get(pr_l10n::keys::MAIN_TOOLBAR_OPEN_FOLDER_TOOL_TIP));
        let open_key = routed_key(
            &router,
            &settings.shortcuts.open_folder,
            KeyModifiers::CONTROL,
            state,
            ReviewCommand::OPEN_FOLDER,
        );
        // The window reads the tips at start and after a settings change, not for each photo: the key is the one that
        // fits the photo on screen, also while none is open yet.
        let fit_key = routed_key(
            &router,
            &settings.shortcuts.toggle_fit,
            KeyModifiers::NONE,
            RouteState {
                has_image: true,
                ..state
            },
            ReviewCommand::TOGGLE_FIT,
        );
        ToolbarTips {
            open_folder: match open_key {
                Some(key) => cull_texts::with_key(&open, &format!("Ctrl+{key}")),
                None => open,
            },
            fit: cull_texts::fit_tool_tip(&code, fit_key.as_deref()),
        }
    }

    /// The hover texts of the workspace frame that name a key; an item without an entry keeps its usual text.
    pub fn frame_key_tips(&self) -> Vec<(WidgetId, String)> {
        let info = self.workspace_frame_info();
        let code = info.language.clone();
        let settings = self.settings();
        let router = ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions);
        let state = self.route_state();
        let mut tips = Vec::new();
        for id in frame::ids() {
            let Some(action) = frame::action(id) else {
                continue;
            };
            let (key, command, modifiers) = match action {
                FrameAction::View(WorkspaceView::Grid) => (KeyId::G, ReviewCommand::SHOW_GRID, KeyModifiers::NONE),
                FrameAction::View(WorkspaceView::Loupe) => (KeyId::E, ReviewCommand::SHOW_LOUPE, KeyModifiers::NONE),
                FrameAction::Module(WorkspaceModule::Develop) => {
                    (KeyId::D, ReviewCommand::SHOW_DEVELOP, KeyModifiers::NONE)
                }
                FrameAction::View(WorkspaceView::Compare) => {
                    let Some(key) = try_parse(Some(&settings.shortcuts.compare)) else {
                        continue;
                    };
                    (key, ReviewCommand::TOGGLE_COMPARE, KeyModifiers::NONE)
                }
                FrameAction::Panel(PanelToggle::Top) => (
                    KeyId::F5,
                    ReviewCommand::toggle_panels(PanelToggle::Top),
                    KeyModifiers::NONE,
                ),
                FrameAction::Panel(PanelToggle::Left) => (
                    KeyId::F7,
                    ReviewCommand::toggle_panels(PanelToggle::Left),
                    KeyModifiers::NONE,
                ),
                FrameAction::Panel(PanelToggle::Right) => (
                    KeyId::F8,
                    ReviewCommand::toggle_panels(PanelToggle::Right),
                    KeyModifiers::NONE,
                ),
                FrameAction::OpenFolder => {
                    tips.push((id, self.toolbar_tips().open_folder));
                    continue;
                }
                _ => continue,
            };
            let routed = router.try_resolve(key, KeyId::NONE, modifiers, state) == Some(command);
            let name = match action {
                FrameAction::Panel(PanelToggle::Top) => Some(cull_texts::top_bar(&code)),
                FrameAction::Panel(PanelToggle::Left) => Some(cull_texts::left_panel(&code)),
                FrameAction::Panel(PanelToggle::Right) => Some(cull_texts::right_panel(&code)),
                _ => frame::tooltip(id, &info),
            };
            if let Some(name) = name {
                let text = if routed {
                    cull_texts::with_key(&name, &key_label(key))
                } else {
                    name
                };
                tips.push((id, text));
            }
        }
        tips
    }
}

/// The same thing to the user: Shift variants of a key are not listed again.
fn same_action(a: ReviewCommand, b: ReviewCommand) -> bool {
    a.kind == b.kind && a.action_index == b.action_index
}

/// `(group, what it does, key)` for every key and modifier the router answers in `state`.
pub(crate) fn help_keys(
    router: &ShortcutRouter,
    settings: &AppSettings,
    state: RouteState,
    code: &str,
) -> Vec<(HelpGroup, String, String)> {
    const MODIFIERS: [(KeyModifiers, &str); 4] = [
        (KeyModifiers::NONE, ""),
        (KeyModifiers::SHIFT, "Shift+"),
        (KeyModifiers::CONTROL, "Ctrl+"),
        (
            KeyModifiers(KeyModifiers::CONTROL.0 | KeyModifiers::SHIFT.0),
            "Ctrl+Shift+",
        ),
    ];
    let mut rows = Vec::new();
    for key in (1..=LAST_KEY).filter_map(KeyId::from_value) {
        if key == KeyId::SYSTEM {
            continue;
        }
        let mut seen: Vec<ReviewCommand> = Vec::new();
        for (modifiers, prefix) in MODIFIERS {
            let Some(command) = router.try_resolve(key, KeyId::NONE, modifiers, state) else {
                continue;
            };
            if seen.iter().any(|earlier| same_action(*earlier, command)) {
                continue;
            }
            seen.push(command);
            let described = match command.kind {
                ReviewCommandType::RunAction => usize::try_from(command.action_index)
                    .ok()
                    .and_then(|at| settings.actions.get(at))
                    .map(|action| {
                        let destination = action.destination.trim();
                        let text = if destination.is_empty() {
                            action.name.clone()
                        } else {
                            format!("{} ({destination})", action.name)
                        };
                        (HelpGroup::Files, text)
                    }),
                _ => cull_texts::help_label(command, code),
            };
            if let Some((group, label)) = described {
                rows.push((group, label, format!("{prefix}{}", key_label(key))));
            }
        }
    }
    rows
}
