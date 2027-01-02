//! Port of `PhotoReview.App.Shared/Input/ShortcutRouter.cs`. Pure: no `windows` crate, no `unsafe`, no clock, no I/O.
//! One key event becomes at most one `ReviewCommand`: the first match in the documented precedence order. Key names go through
//! `services::shortcut_key_name::try_parse`. Includes the default-editor binding and step 12f.

use pr_core::metadata::{Flag, Label, Rating, XmpChange};
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};

use crate::input::feature_keys::{FeatureKey, FeatureKeySet};
use crate::input::key_id::KeyId;
use crate::input::primitives::KeyModifiers;
use crate::input::review_command::{PanelToggle, ReviewCommand};
use crate::services::shortcut_key_name::try_parse;
use crate::workspace::strip::GridKey;

/// Rust-only (C8): which survey keys are on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SurveyKeys {
    /// The host has no survey: the router behaves as C#.
    #[default]
    Off,
    /// The survey is closed: `S` marks, `N` opens.
    Closed,
    /// The survey is open.
    Open,
}

impl SurveyKeys {
    /// `cells`: the cells of the open survey, `Some(0)` while it is closed, `None` without a survey.
    pub fn of(cells: Option<usize>) -> Self {
        match cells {
            None => Self::Off,
            Some(0) => Self::Closed,
            Some(_) => Self::Open,
        }
    }
}

/// Rust-only (W4, plan section 1.7): which keys of the workspace layout are on. `Off` is the Classic layout.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorkspaceKeys {
    /// Classic: the router answers as without the workspace.
    #[default]
    Off,
    Loupe,
    Grid,
    Compare,
    Survey,
    /// The Develop module, also while it waits for its photo.
    Develop,
    /// The crop frame is open (W15).
    Crop,
    /// The mask tool is open: its keys never delete or rate a photo.
    Mask,
    /// The neutral point picker is open: Develop's keys, and Enter closes it.
    Pick,
    /// The guided upright tool is open: Develop's keys, but Enter is its "Done" and no key deletes or rates a photo.
    Upright,
}

/// The per-event flags of C# `TryResolve`: `isFullscreen`, `hasImage`, `hasComparePair`, `isCompareVisible`,
/// `hasCapturePair`, plus the Rust-only flags. Built with [`RouteState::new`], which applies the C# defaults of the
/// optional flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RouteState {
    pub is_fullscreen: bool,
    pub has_image: bool,
    pub has_compare_pair: bool,
    pub is_compare_visible: bool,
    pub has_capture_pair: bool,
    /// Rust-only (R5a): the rating, flag and label keys are on. Off: the router behaves as C#.
    pub rating_enabled: bool,
    /// Rust-only (L8): there is a collection store, so `B` toggles the Quick Collection.
    pub collections_enabled: bool,
    /// Rust-only (C8): the survey keys.
    pub survey: SurveyKeys,
    /// Rust-only (E4): edit mode is open: its keys act, the rating keys do not (they do in the workspace), Esc closes
    /// it.
    pub is_edit_mode: bool,
    /// Rust-only (W4): the workspace keys.
    pub workspace: WorkspaceKeys,
    /// Rust-only: a point of the tone curve is selected on screen: the recycle key is about it, not the photo.
    pub curve_point: bool,
    /// Rust-only: the feature keys that are on. Empty: none of them exists.
    pub features: FeatureKeySet,
    /// Rust-only: Basic mode. Every Rust-only key is off, whatever the other flags say.
    pub basic: bool,
    /// Rust-only: rating is connected but switched off: a free rating key says so.
    pub rating_hint: bool,
    /// Rust-only: the fixed keys of the application (F1, Ctrl+comma) are on.
    pub app_keys: bool,
}

impl RouteState {
    /// C# defaults of the optional flags: `hasComparePair = true`, `isCompareVisible = false`, `hasCapturePair = false`.
    /// Note: the compare default is `true`, not `false` (a `Default` derive would be wrong).
    pub fn new(is_fullscreen: bool, has_image: bool) -> Self {
        Self {
            is_fullscreen,
            has_image,
            has_compare_pair: true,
            is_compare_visible: false,
            has_capture_pair: false,
            rating_enabled: false,
            collections_enabled: false,
            survey: SurveyKeys::Off,
            is_edit_mode: false,
            workspace: WorkspaceKeys::Off,
            curve_point: false,
            features: FeatureKeySet::default(),
            basic: false,
            rating_hint: false,
            app_keys: false,
        }
    }

    /// Basic mode: the flags of the C# router only.
    fn without_extras(self) -> Self {
        Self {
            is_edit_mode: false,
            workspace: WorkspaceKeys::Off,
            rating_enabled: false,
            collections_enabled: false,
            survey: SurveyKeys::Off,
            curve_point: false,
            features: FeatureKeySet::default(),
            rating_hint: false,
            app_keys: false,
            ..self
        }
    }
}

/// C# `_actionKeys` entry `(KeyId Key, int Index)`. `index` is the position in the FULL `Actions` list, so an action
/// with an empty or unparseable shortcut still takes its index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActionBinding {
    pub key: KeyId,
    pub index: usize,
    /// Rust-only (W4): the action at this position still has its default key, operation and destination, so a
    /// workspace key that wins over a default binding wins over it.
    pub is_default: bool,
}

/// The single-key bindings of C# (`_fullscreenKey` ... `_renameFileKey`). `None` = disabled (empty or unparseable).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Bindings {
    fullscreen: Option<KeyId>,
    next_folder: Option<KeyId>,
    previous_folder: Option<KeyId>,
    first_image: Option<KeyId>,
    last_image: Option<KeyId>,
    toggle_info_overlay: Option<KeyId>,
    zoom_actual_size: Option<KeyId>,
    undo: Option<KeyId>,
    compare: Option<KeyId>,
    recycle: Option<KeyId>,
    skip: Option<KeyId>,
    toggle_fit: Option<KeyId>,
    zoom_in: Option<KeyId>,
    zoom_out: Option<KeyId>,
    next: Option<KeyId>,
    previous: Option<KeyId>,
    move_to_folder: Option<KeyId>,
    copy_to_folder: Option<KeyId>,
    click_zoom: Option<KeyId>,
    fit_width: Option<KeyId>,
    fit_width2: Option<KeyId>,
    fit_height: Option<KeyId>,
    /// the main-row `+` key, an alias of a numpad-`Add` zoom-in binding (see [`main_row_alias`]).
    zoom_in_alias: Option<KeyId>,
    /// The main-row `-` key, an alias of a numpad-`Subtract` zoom-out binding.
    zoom_out_alias: Option<KeyId>,
    toggle_keep_zoom: Option<KeyId>,
    open_folder: Option<KeyId>,
    custom_zoom: Option<KeyId>,
    toggle_capture_member: Option<KeyId>,
    refresh: Option<KeyId>,
    open_in_default_editor: Option<KeyId>,
    rename_file: Option<KeyId>,
}

/// C# `ShortcutRouter`: the key table built from the settings. Holds no UI state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShortcutRouter {
    bindings: Bindings,
    actions: Vec<ActionBinding>,
}

impl ShortcutRouter {
    /// C# `new ShortcutRouter()` (no settings): nothing is bound. `Escape` still closes the window (it needs no binding).
    pub fn new() -> Self {
        Self::default()
    }

    /// C# `new ShortcutRouter(settings)`: [`ShortcutRouter::new`] followed by [`ShortcutRouter::rebuild`].
    pub fn from_settings(shortcuts: &ShortcutMappings, actions: &[ReviewAction]) -> Self {
        let mut router = Self::new();
        router.rebuild(shortcuts, actions);
        router
    }

    /// C# `Rebuild(AppSettings)`: every binding and every action binding is recomputed. No stale key survives, and
    /// an action list shorter than before drops the old indices.
    pub fn rebuild(&mut self, shortcuts: &ShortcutMappings, actions: &[ReviewAction]) {
        let p = |text: &str| parse_key(Some(text));
        self.bindings = Bindings {
            fullscreen: p(&shortcuts.fullscreen),
            next_folder: p(&shortcuts.next_folder),
            previous_folder: p(&shortcuts.previous_folder),
            first_image: p(&shortcuts.first_image),
            last_image: p(&shortcuts.last_image),
            toggle_info_overlay: p(&shortcuts.toggle_info_overlay),
            zoom_actual_size: p(&shortcuts.zoom_actual_size),
            undo: p(&shortcuts.undo),
            compare: p(&shortcuts.compare),
            recycle: p(&shortcuts.send_to_recycle_bin),
            skip: p(&shortcuts.skip),
            toggle_fit: p(&shortcuts.toggle_fit),
            zoom_in: p(&shortcuts.zoom_in),
            zoom_out: p(&shortcuts.zoom_out),
            next: p(&shortcuts.next),
            previous: p(&shortcuts.previous),
            move_to_folder: p(&shortcuts.move_to_folder),
            copy_to_folder: p(&shortcuts.copy_to_folder),
            click_zoom: p(&shortcuts.click_zoom),
            fit_width: p(&shortcuts.fit_width),
            fit_width2: p(&shortcuts.fit_width2),
            fit_height: p(&shortcuts.fit_height),
            toggle_keep_zoom: p(&shortcuts.toggle_keep_zoom),
            open_folder: p(&shortcuts.open_folder),
            custom_zoom: p(&shortcuts.custom_zoom),
            toggle_capture_member: p(&shortcuts.toggle_capture_member),
            refresh: p(&shortcuts.refresh),
            open_in_default_editor: p(&shortcuts.open_in_default_editor),
            rename_file: p(&shortcuts.rename_file),
            zoom_in_alias: None,
            zoom_out_alias: None,
        };
        self.bindings.zoom_in_alias =
            main_row_alias(&self.bindings, self.bindings.zoom_in, KeyId::ADD, KeyId::OEM_PLUS);
        self.bindings.zoom_out_alias = main_row_alias(
            &self.bindings,
            self.bindings.zoom_out,
            KeyId::SUBTRACT,
            KeyId::OEM_MINUS,
        );
        // The index is the position in the FULL list: a skipped entry does not renumber the later ones.
        let defaults = ReviewAction::defaults(&|_| String::new(), "");
        self.actions = actions
            .iter()
            .enumerate()
            .filter_map(|(index, action)| {
                let key = p(&action.shortcut)?;
                let is_default = defaults.get(index).is_some_and(|default| {
                    p(&default.shortcut) == Some(key)
                        && default.operation == action.operation
                        && default.destination == action.destination
                });
                Some(ActionBinding { key, index, is_default })
            })
            .collect();
    }

    /// C# `TryResolve`. `key` is the pressed key, `system_key` the `Key.System` payload (`KeyId::None` when the event
    /// is not a system key), `modifiers` the raw ModifierKeys bit set. Returns the first command of the precedence
    /// order, or `None`. Only the fullscreen binding looks at `system_key`; every other rule uses `key`.
    pub fn try_resolve(
        &self,
        key: KeyId,
        system_key: KeyId,
        modifiers: KeyModifiers,
        state: RouteState,
    ) -> Option<ReviewCommand> {
        let state = if state.basic { state.without_extras() } else { state };
        let b = &self.bindings;
        let pressed = if key == KeyId::SYSTEM { system_key } else { key };
        let is = |binding: Option<KeyId>| binding == Some(key);
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let bare = modifiers == KeyModifiers::NONE;
        // (deliberate divergence from C#, which ignored the modifiers of most bindings): Ctrl, Alt or the Windows key on a
        // LETTER or DIGIT key is a chord of the system or of other programs (Ctrl+C is not "compare", Ctrl+W is not "fit width", Ctrl+R is not
        // "refresh"), so the plain bindings on those keys skip it. Not affected: function, arrow, paging and other keys (Ctrl+Right still navigates,
        // an F9 editor key still works with any modifier), the zoom keys (Ctrl+= and Ctrl+- are the usual zoom chords) and toggle fit (a C# test pins
        // Ctrl+F); Shift stays free everywhere (it is how `+` is typed and it picks the folder dialog of move and copy).
        let chord = (modifiers.contains(KeyModifiers::CONTROL)
            || modifiers.contains(KeyModifiers::ALT)
            || modifiers.contains(KeyModifiers::WINDOWS))
            && is_letter_or_digit(key);

        if b.fullscreen == Some(pressed) {
            return Some(ReviewCommand::FULLSCREEN);
        }
        // Rust-only: before the workspace keys and every Esc rule, also without a photo and in full screen.
        if let Some(feature) = self.feature_command(key, modifiers, state) {
            return Some(ReviewCommand::feature(feature));
        }
        // Rust-only: F1 lists the keys and Ctrl+comma opens Settings, while the user has bound neither.
        if state.app_keys && self.is_free(key) {
            if bare && key == KeyId::F1 {
                return Some(ReviewCommand::SHORTCUT_HELP);
            }
            if modifiers == KeyModifiers::CONTROL && key == KeyId::OEM_COMMA {
                return Some(ReviewCommand::SHOW_SETTINGS);
            }
        }
        // Rust-only (W4): the workspace keys come before every other rule; Classic never gets here.
        if state.workspace != WorkspaceKeys::Off
            && let Some(answer) = self.workspace_command(key, modifiers, state)
        {
            return answer;
        }
        // Rust-only (E4).
        if state.is_edit_mode && key == KeyId::ESCAPE {
            return Some(ReviewCommand::TOGGLE_EDIT);
        }
        if key == KeyId::ESCAPE {
            // Rust-only (C8): the survey closes first, also in full screen.
            if state.survey == SurveyKeys::Open {
                return Some(ReviewCommand::TOGGLE_SURVEY);
            }
            return Some(if state.is_fullscreen {
                ReviewCommand::EXIT_FULLSCREEN
            } else {
                ReviewCommand::CLOSE
            });
        }
        if !chord && is(b.next_folder) {
            return Some(ReviewCommand::NEXT_FOLDER);
        }
        if !chord && is(b.previous_folder) {
            return Some(ReviewCommand::PREVIOUS_FOLDER);
        }
        if !chord && is(b.first_image) {
            return state.has_image.then_some(ReviewCommand::FIRST_IMAGE);
        }
        if !chord && is(b.last_image) {
            return state.has_image.then_some(ReviewCommand::LAST_IMAGE);
        }
        // Rust-only: the quick edit of Classic has the edit keys of Develop; Ctrl+Z never reaches the file undo there.
        if state.is_edit_mode
            && state.workspace == WorkspaceKeys::Off
            && let Some(command) = self.classic_edit_command(key, modifiers)
        {
            return Some(command);
        }
        if is(b.undo) && ctrl {
            return Some(ReviewCommand::UNDO);
        }
        if !chord && is(b.toggle_info_overlay) {
            return Some(ReviewCommand::TOGGLE_INFO_OVERLAY);
        }
        if !chord && is(b.toggle_keep_zoom) {
            return Some(ReviewCommand::TOGGLE_KEEP_ZOOM);
        }
        if is(b.open_folder) && ctrl {
            return Some(ReviewCommand::OPEN_FOLDER);
        }
        if !state.has_image {
            return None;
        }
        // Rust-only (E4): not in Compare or the survey.
        if !state.basic
            && !state.is_compare_visible
            && let Some(command) = self.edit_command(key, modifiers, state.is_edit_mode)
        {
            return Some(command);
        }
        // Rust-only (E6): Ctrl+E is a fixed key; a binding of the user that keeps every chord still wins. Not in a survey.
        if key == KeyId::E
            && !state.basic
            && state.survey != SurveyKeys::Open
            && modifiers == KeyModifiers::CONTROL
            && !(is(b.toggle_fit) || is(b.zoom_in) || is(b.zoom_out))
        {
            return Some(ReviewCommand::EXPORT_JPEG);
        }
        // Rust-only: Ctrl+K adds keywords, in the same way fixed. Bare `K` stays Keep Zoom.
        if key == KeyId::K
            && state.rating_enabled
            && state.survey != SurveyKeys::Open
            && !matches!(
                state.workspace,
                WorkspaceKeys::Crop | WorkspaceKeys::Mask | WorkspaceKeys::Pick | WorkspaceKeys::Upright
            )
            && (!state.is_edit_mode || state.workspace != WorkspaceKeys::Off)
            && modifiers == KeyModifiers::CONTROL
            && !(is(b.toggle_fit) || is(b.zoom_in) || is(b.zoom_out))
        {
            return Some(ReviewCommand::ADD_KEYWORDS);
        }
        // Rust-only (R5a).
        if state.rating_enabled
            && let Some(command) = self.rating_command(key, modifiers)
        {
            // Rust-only (E4): a key that would rate does nothing in edit mode (it does not fall back to a zoom).
            // (W4) The workspace Develop rates like Library.
            return (!state.is_edit_mode || state.workspace != WorkspaceKeys::Off).then_some(command);
        }
        // Rust-only: with rating switched off a free rating key says where to turn it on. 1 to 4 keep their zoom.
        if state.rating_hint
            && (!state.is_edit_mode || state.workspace != WorkspaceKeys::Off)
            && (bare || modifiers == KeyModifiers::SHIFT)
            && matches!(
                key,
                KeyId::P | KeyId::X | KeyId::U | KeyId::D0 | KeyId::D5 | KeyId::D6 | KeyId::D7 | KeyId::D8 | KeyId::D9
            )
            && self.is_free(key)
        {
            return Some(ReviewCommand::RATING_OFF_HINT);
        }
        // Rust-only (L8): a key the user bound to a command or an action keeps that meaning.
        let collection_keys = !state.is_edit_mode || state.workspace != WorkspaceKeys::Off;
        if state.collections_enabled && collection_keys && bare && key == KeyId::B && self.is_free(key) {
            return Some(ReviewCommand::TOGGLE_QUICK_COLLECTION);
        }
        // Rust-only (C8). A key the user bound to a command or an action keeps that meaning.
        if state.survey != SurveyKeys::Off && !state.is_edit_mode && bare && self.is_free(key) {
            let open = state.survey == SurveyKeys::Open;
            match key {
                KeyId::N => return Some(ReviewCommand::TOGGLE_SURVEY),
                KeyId::S if !open => return Some(ReviewCommand::MARK_FOR_SURVEY),
                KeyId::BACK if open => return Some(ReviewCommand::SURVEY_DROP),
                KeyId::LEFT if open => return Some(ReviewCommand::SURVEY_PREVIOUS),
                KeyId::RIGHT if open => return Some(ReviewCommand::SURVEY_NEXT),
                _ => {}
            }
        }
        if !chord && is(b.compare) {
            let nothing_to_toggle = !state.is_compare_visible && !state.has_compare_pair;
            if nothing_to_toggle {
                // Rust-only (W4): the workspace compares the photo with another one.
                return (state.workspace != WorkspaceKeys::Off).then_some(ReviewCommand::TWO_PHOTO_VIEW);
            }
            return Some(ReviewCommand::TOGGLE_COMPARE);
        }
        if !chord && is(b.toggle_capture_member) && state.has_capture_pair && !state.is_compare_visible {
            return Some(ReviewCommand::TOGGLE_CAPTURE_MEMBER);
        }
        if bare {
            if let Some(binding) = self.actions.iter().find(|a| a.key == key) {
                // Action counts are tiny; saturate rather than wrap on the impossible overflow.
                return Some(ReviewCommand::action(i32::try_from(binding.index).unwrap_or(i32::MAX)));
            }
            if is(b.recycle) {
                return Some(ReviewCommand::RECYCLE);
            }
            if is(b.rename_file) {
                return Some(ReviewCommand::RENAME_FILE);
            }
        }
        let simple: [(Option<KeyId>, ReviewCommand); 14] = [
            (b.skip, ReviewCommand::SKIP),
            (b.toggle_fit, ReviewCommand::TOGGLE_FIT),
            (b.zoom_in, ReviewCommand::ZOOM_IN),
            (b.zoom_out, ReviewCommand::ZOOM_OUT),
            (b.zoom_actual_size, ReviewCommand::ZOOM_ACTUAL_SIZE),
            (b.click_zoom, ReviewCommand::CLICK_ZOOM),
            (b.fit_width, ReviewCommand::FIT_WIDTH),
            (b.fit_width2, ReviewCommand::FIT_WIDTH2),
            (b.fit_height, ReviewCommand::FIT_HEIGHT),
            (b.custom_zoom, ReviewCommand::CUSTOM_ZOOM),
            (b.refresh, ReviewCommand::REFRESH),
            (b.open_in_default_editor, ReviewCommand::OPEN_IN_DEFAULT_EDITOR),
            (b.next, ReviewCommand::NEXT),
            (b.previous, ReviewCommand::PREVIOUS),
        ];
        // Zoom in and out and toggle fit keep every chord.
        for (binding, command) in &simple {
            let exempt = matches!(
                *command,
                ReviewCommand::ZOOM_IN | ReviewCommand::ZOOM_OUT | ReviewCommand::TOGGLE_FIT
            );
            if is(*binding) && (!chord || exempt) {
                // Rust-only (C8): in the survey the next and previous keys select a cell.
                return Some(match *command {
                    ReviewCommand::NEXT if state.survey == SurveyKeys::Open => ReviewCommand::SURVEY_NEXT,
                    ReviewCommand::PREVIOUS if state.survey == SurveyKeys::Open => ReviewCommand::SURVEY_PREVIOUS,
                    other => other,
                });
            }
        }
        // the main-row `+` / `-` zoom like the numpad keys, with Ctrl or Shift but not with Alt or the Windows key.
        if !modifiers.contains(KeyModifiers::ALT) && !modifiers.contains(KeyModifiers::WINDOWS) {
            if Some(key) == b.zoom_in_alias {
                return Some(ReviewCommand::ZOOM_IN);
            }
            if Some(key) == b.zoom_out_alias {
                return Some(ReviewCommand::ZOOM_OUT);
            }
        }
        if !ctrl {
            let force_picker = modifiers.contains(KeyModifiers::SHIFT);
            if is(b.move_to_folder) {
                return Some(ReviewCommand::move_to_folder(force_picker));
            }
            if is(b.copy_to_folder) {
                return Some(ReviewCommand::copy_to_folder(force_picker));
            }
        }
        None
    }

    /// Rust-only: the keys of the Classic quick edit that the workspace has in Develop: the edit history, copy and
    /// paste of the edit, and `\` for Before/After while it is free.
    fn classic_edit_command(&self, key: KeyId, modifiers: KeyModifiers) -> Option<ReviewCommand> {
        let b = &self.bindings;
        let is = |binding: Option<KeyId>| binding == Some(key);
        let bare = modifiers == KeyModifiers::NONE;
        let ctrl_shift = modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let zooms = is(b.toggle_fit) || is(b.zoom_in) || is(b.zoom_out);
        if modifiers.contains(KeyModifiers::CONTROL) && (is(b.undo) || (key == KeyId::Z && !zooms)) {
            return Some(ReviewCommand::EDIT_UNDO);
        }
        if modifiers == KeyModifiers::CONTROL && key == KeyId::Y && self.over_default(key) {
            return Some(ReviewCommand::EDIT_REDO);
        }
        if ctrl_shift && key == KeyId::C {
            return Some(ReviewCommand::COPY_EDITS);
        }
        if ctrl_shift && key == KeyId::V {
            return Some(ReviewCommand::PASTE_EDITS);
        }
        if bare && (key == KeyId::OEM5 || key == KeyId::OEM102) && self.is_free(key) {
            return Some(ReviewCommand::TOGGLE_BEFORE_AFTER);
        }
        None
    }

    /// Rust-only: the keys of the features that are on. Esc stops the slideshow whatever else it would do; every other
    /// key yields to a binding of the user.
    fn feature_command(&self, key: KeyId, modifiers: KeyModifiers, state: RouteState) -> Option<FeatureKey> {
        let set = state.features;
        if set.is_empty() {
            return None;
        }
        let bare = modifiers == KeyModifiers::NONE;
        let shift = modifiers == KeyModifiers::SHIFT;
        let ctrl = modifiers == KeyModifiers::CONTROL;
        let ctrl_shift = modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let library = matches!(state.workspace, WorkspaceKeys::Loupe | WorkspaceKeys::Grid);
        let found = match key {
            KeyId::ESCAPE => Some(FeatureKey::SlideStop),
            KeyId::F12 if bare && self.is_free(key) => Some(FeatureKey::SecondToggle),
            KeyId::F12 if shift && self.is_free(key) => Some(FeatureKey::SecondMode),
            KeyId::F12 if ctrl && self.is_free(key) => Some(FeatureKey::SecondLock),
            KeyId::SPACE if bare && self.over_default(key) => {
                if set.contains(FeatureKey::SlidePause) {
                    Some(FeatureKey::SlidePause)
                } else {
                    Some(FeatureKey::VideoPlay)
                }
            }
            KeyId::G if library && ctrl && self.is_free(key) => Some(FeatureKey::StackGroup),
            KeyId::G if library && ctrl_shift && self.is_free(key) => Some(FeatureKey::StackUngroup),
            KeyId::G if library && shift && self.is_free(key) => Some(FeatureKey::StackToggle),
            KeyId::S if library && shift && self.is_free(key) => Some(FeatureKey::StackTop),
            KeyId::OEM_COMMA if bare && self.is_free(key) => Some(FeatureKey::VideoBack),
            KeyId::OEM_PERIOD if bare && self.is_free(key) => Some(FeatureKey::VideoForward),
            KeyId::OEM2 if bare && self.is_free(key) => Some(FeatureKey::VideoMute),
            // Classic only: the workspace has its filter bar.
            KeyId::L
                if ctrl
                    && state.workspace == WorkspaceKeys::Off
                    && state.survey != SurveyKeys::Open
                    && !state.is_edit_mode
                    && self.is_free(key) =>
            {
                Some(FeatureKey::PickFilter)
            }
            _ => None,
        };
        found.filter(|feature| set.contains(*feature))
    }

    /// Rust-only (W4): the key table of the workspace (plan section 1.7). `None`: the other rules decide. `Some(None)`:
    /// the key does nothing. A "free" key acts only while nothing of the user is bound to it; an "over default" key
    /// ([`over_default`](Self::over_default)) also wins over a binding that still has its default value.
    fn workspace_command(
        &self,
        key: KeyId,
        modifiers: KeyModifiers,
        state: RouteState,
    ) -> Option<Option<ReviewCommand>> {
        let b = &self.bindings;
        let is = |binding: Option<KeyId>| binding == Some(key);
        let ctrl = modifiers.contains(KeyModifiers::CONTROL);
        let bare = modifiers == KeyModifiers::NONE;
        let shift = modifiers == KeyModifiers::SHIFT;
        let ctrl_shift = modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT;
        let develop = matches!(
            state.workspace,
            WorkspaceKeys::Develop
                | WorkspaceKeys::Crop
                | WorkspaceKeys::Mask
                | WorkspaceKeys::Pick
                | WorkspaceKeys::Upright
        );
        let grid = state.workspace == WorkspaceKeys::Grid;
        let found = |command: ReviewCommand| Some(Some(command));

        // Never closes the window.
        if key == KeyId::ESCAPE {
            return found(if state.is_fullscreen {
                ReviewCommand::EXIT_FULLSCREEN
            } else {
                ReviewCommand::WORKSPACE_ESCAPE
            });
        }
        // Develop: Ctrl+Z is the edit history and never reaches the file undo, also with an empty history.
        let zooms = is(b.toggle_fit) || is(b.zoom_in) || is(b.zoom_out);
        if develop && ctrl && (is(b.undo) || (key == KeyId::Z && !zooms)) {
            return found(ReviewCommand::EDIT_UNDO);
        }
        if state.workspace == WorkspaceKeys::Mask
            && let Some(answer) = self.mask_command(key, modifiers)
        {
            return Some(answer);
        }
        if state.workspace == WorkspaceKeys::Upright
            && let Some(answer) = self.guide_command(key, modifiers)
        {
            return Some(answer);
        }
        if key == KeyId::TAB && (bare || shift) {
            return found(ReviewCommand::toggle_panels(if shift {
                PanelToggle::All
            } else {
                PanelToggle::Sides
            }));
        }
        if bare && self.is_free(key) {
            let panel = match key {
                KeyId::F5 => Some(PanelToggle::Top),
                KeyId::F6 => Some(PanelToggle::Film),
                KeyId::F7 => Some(PanelToggle::Left),
                KeyId::F8 => Some(PanelToggle::Right),
                _ => None,
            };
            if let Some(which) = panel {
                return found(ReviewCommand::toggle_panels(which));
            }
        }
        if !state.has_image {
            return None;
        }
        // The selected point of the tone curve goes, not the photo.
        if state.curve_point && bare && is(b.recycle) {
            return found(ReviewCommand::CURVE_DELETE);
        }
        // Library only: the Loupe and the grid have a selection.
        if modifiers == KeyModifiers::CONTROL
            && key == KeyId::A
            && matches!(state.workspace, WorkspaceKeys::Loupe | WorkspaceKeys::Grid)
            && self.is_free(key)
        {
            return found(ReviewCommand::SELECT_ALL);
        }
        // Rust-only: Auto, of the photo in Develop or of the selection; without either nothing happens.
        if modifiers == KeyModifiers::CONTROL
            && key == KeyId::U
            && (develop || matches!(state.workspace, WorkspaceKeys::Loupe | WorkspaceKeys::Grid))
            && self.is_free(key)
        {
            return found(ReviewCommand::AUTO_TONE);
        }
        // Rust-only (multi-select): the same place pastes onto the selection; without one nothing happens.
        if ctrl_shift
            && key == KeyId::V
            && matches!(state.workspace, WorkspaceKeys::Loupe | WorkspaceKeys::Grid)
            && self.is_free(key)
        {
            return found(ReviewCommand::PASTE_EDITS);
        }
        if bare && self.is_free(key) {
            match key {
                KeyId::G => return found(ReviewCommand::SHOW_GRID),
                KeyId::E => return found(ReviewCommand::SHOW_LOUPE),
                KeyId::D => return found(ReviewCommand::SHOW_DEVELOP),
                _ => {}
            }
        }
        if grid {
            if bare {
                let arrow = match key {
                    KeyId::LEFT => Some(GridKey::Left),
                    KeyId::RIGHT => Some(GridKey::Right),
                    KeyId::UP => Some(GridKey::Up),
                    KeyId::DOWN => Some(GridKey::Down),
                    _ => None,
                };
                if let Some(arrow) = arrow {
                    return found(ReviewCommand::grid_move(arrow));
                }
            }
            if bare && self.over_default(key) {
                match key {
                    KeyId::PAGE_UP => return found(ReviewCommand::grid_move(GridKey::PageUp)),
                    KeyId::PAGE_DOWN => return found(ReviewCommand::grid_move(GridKey::PageDown)),
                    KeyId::ENTER => return found(ReviewCommand::SHOW_LOUPE),
                    _ => {}
                }
            }
            if !modifiers.contains(KeyModifiers::ALT)
                && !modifiers.contains(KeyModifiers::WINDOWS)
                && self.over_default(key)
            {
                match key {
                    KeyId::ADD | KeyId::OEM_PLUS => return found(ReviewCommand::cell_size(1)),
                    KeyId::SUBTRACT | KeyId::OEM_MINUS => return found(ReviewCommand::cell_size(-1)),
                    _ => {}
                }
            }
        }
        if bare && !grid && key == KeyId::Z && self.over_default(key) {
            return found(ReviewCommand::ZOOM_TOGGLE_ACTUAL);
        }
        if bare && (key == KeyId::OEM5 || key == KeyId::OEM102) && self.is_free(key) {
            return found(if develop {
                ReviewCommand::TOGGLE_BEFORE_AFTER
            } else {
                ReviewCommand::TOGGLE_FILTER_BAR
            });
        }
        if develop {
            if bare && key == KeyId::R && self.over_default(key) {
                return found(ReviewCommand::TOGGLE_CROP);
            }
            if bare && key == KeyId::Q && self.is_free(key) {
                return found(ReviewCommand::TOGGLE_SPOT);
            }
            // The copy dialog must not open in the middle of an edit.
            if (bare || shift) && key == KeyId::Y && self.over_default(key) {
                return Some(None);
            }
            if modifiers == KeyModifiers::CONTROL && key == KeyId::Y && self.over_default(key) {
                return found(ReviewCommand::EDIT_REDO);
            }
            if ctrl_shift && key == KeyId::C {
                return found(ReviewCommand::COPY_EDITS);
            }
            if ctrl_shift && key == KeyId::V {
                return found(ReviewCommand::PASTE_EDITS);
            }
        }
        if ctrl_shift && key == KeyId::E && state.survey != SurveyKeys::Open && !zooms {
            return found(ReviewCommand::EXPORT_JPEG);
        }
        // The crop frame owns Enter: it closes the frame and must not reach the Move action.
        if state.workspace == WorkspaceKeys::Crop && bare && key == KeyId::ENTER {
            return found(ReviewCommand::TOGGLE_CROP);
        }
        // Enter closes the picker (the same command as Esc) and must not reach the Move action either.
        if state.workspace == WorkspaceKeys::Pick && bare && key == KeyId::ENTER {
            return found(ReviewCommand::WORKSPACE_ESCAPE);
        }
        None
    }

    /// The keys the open mask tool takes from every binding of the user, in the form of
    /// [`workspace_command`](Self::workspace_command). Enter and Backspace are the tool's own; the recycle key is
    /// refused, and so is a key that would rate, flag or label; the keys that choose and change a value of the whole photo
    /// do nothing. `[` and `]` are the size of a spot or of the brush, `E` paints or erases with it. Actions, move
    /// and rename keep their keys.
    fn mask_command(&self, key: KeyId, modifiers: KeyModifiers) -> Option<Option<ReviewCommand>> {
        let bare = modifiers == KeyModifiers::NONE;
        let shift = modifiers == KeyModifiers::SHIFT;
        match key {
            // The same command as Esc: it closes the tool first.
            KeyId::ENTER if bare => Some(Some(ReviewCommand::WORKSPACE_ESCAPE)),
            KeyId::BACK if bare => Some(Some(ReviewCommand::MASK_DELETE)),
            // Would reset every edit.
            KeyId::BACK if shift => Some(None),
            _ if bare && self.bindings.recycle == Some(key) => Some(Some(ReviewCommand::MASK_NO_RECYCLE)),
            _ if self.rating_command(key, modifiers).is_some() => Some(Some(ReviewCommand::MASK_NO_RATING)),
            // The size of the selected spot or of the brush; a gradient and a radial mask ignore them.
            KeyId::OEM_OPEN_BRACKETS if bare && self.is_free(key) => Some(Some(ReviewCommand::MASK_SMALLER)),
            KeyId::OEM_CLOSE_BRACKETS if bare && self.is_free(key) => Some(Some(ReviewCommand::MASK_LARGER)),
            // Would change the whole photo while the panel shows the mask.
            KeyId::UP | KeyId::DOWN | KeyId::OEM_OPEN_BRACKETS | KeyId::OEM_CLOSE_BRACKETS
                if (bare || shift) && self.is_free(key) =>
            {
                Some(None)
            }
            // So would the fine step.
            KeyId::OEM_OPEN_BRACKETS | KeyId::OEM_CLOSE_BRACKETS
                if modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT && self.is_free(key) =>
            {
                Some(None)
            }
            KeyId::O if bare && self.over_default(key) => Some(Some(ReviewCommand::MASK_OVERLAY)),
            KeyId::E if bare && self.is_free(key) => Some(Some(ReviewCommand::MASK_ERASE)),
            _ => None,
        }
    }

    /// The keys the open guided upright tool takes from every binding of the user, in the form of
    /// [`workspace_command`](Self::workspace_command). Enter is "Done"; Backspace and the recycle key take the last line
    /// away; a key that would rate, flag or label is refused.
    fn guide_command(&self, key: KeyId, modifiers: KeyModifiers) -> Option<Option<ReviewCommand>> {
        let bare = modifiers == KeyModifiers::NONE;
        match key {
            KeyId::ENTER if bare => Some(Some(ReviewCommand::GUIDE_DONE)),
            KeyId::BACK if bare => Some(Some(ReviewCommand::GUIDE_DELETE)),
            // Would reset every edit.
            KeyId::BACK if modifiers == KeyModifiers::SHIFT => Some(None),
            _ if bare && self.bindings.recycle == Some(key) => Some(Some(ReviewCommand::GUIDE_DELETE)),
            _ if self.rating_command(key, modifiers).is_some() => Some(Some(ReviewCommand::GUIDE_NO_RATING)),
            _ => None,
        }
    }

    /// Rust-only (W4): no binding the user changed uses `key`; the listed default bindings do not count.
    fn over_default(&self, key: KeyId) -> bool {
        let mut user = self.bindings;
        for (binding, default) in [
            (&mut user.previous_folder, KeyId::PAGE_UP),
            (&mut user.next_folder, KeyId::PAGE_DOWN),
            (&mut user.undo, KeyId::Z),
            (&mut user.refresh, KeyId::R),
            (&mut user.copy_to_folder, KeyId::Y),
            (&mut user.zoom_in, KeyId::ADD),
            (&mut user.zoom_out, KeyId::SUBTRACT),
            (&mut user.open_folder, KeyId::O),
            (&mut user.skip, KeyId::SPACE),
        ] {
            if *binding == Some(default) {
                *binding = None;
            }
        }
        !user.claims(key)
            && !self
                .actions
                .iter()
                .any(|action| action.key == key && !action.is_default)
    }

    /// Rust-only (E4): `E` opens and closes edit mode; in it Up/Down choose a parameter (Shift: group), `[`/`]` change it (Shift: large
    /// step, Ctrl+Shift: fine step), Backspace resets it (Shift: all) and Ctrl+`[`/`]` turns the photo. A key the user bound
    /// to a command or an action keeps that meaning.
    fn edit_command(&self, key: KeyId, modifiers: KeyModifiers, editing: bool) -> Option<ReviewCommand> {
        let bare = modifiers == KeyModifiers::NONE;
        let shift = modifiers == KeyModifiers::SHIFT;
        if editing && modifiers == KeyModifiers::CONTROL && self.is_free(key) {
            match key {
                KeyId::OEM_OPEN_BRACKETS => return Some(ReviewCommand::edit_turn(-1)),
                KeyId::OEM_CLOSE_BRACKETS => return Some(ReviewCommand::edit_turn(1)),
                _ => {}
            }
        }
        // Not Ctrl+Alt, which is AltGr on many layouts, and not Alt, which arrives as a system key.
        if editing && modifiers == KeyModifiers::CONTROL | KeyModifiers::SHIFT && self.is_free(key) {
            match key {
                KeyId::OEM_OPEN_BRACKETS => return Some(ReviewCommand::edit_adjust_fine(-1)),
                KeyId::OEM_CLOSE_BRACKETS => return Some(ReviewCommand::edit_adjust_fine(1)),
                _ => {}
            }
        }
        if !(bare || shift) || !self.is_free(key) {
            return None;
        }
        if bare && key == KeyId::E {
            return Some(ReviewCommand::TOGGLE_EDIT);
        }
        if !editing {
            return None;
        }
        match key {
            KeyId::UP if bare => Some(ReviewCommand::edit_select(-1)),
            KeyId::DOWN if bare => Some(ReviewCommand::edit_select(1)),
            KeyId::UP => Some(ReviewCommand::edit_select_group(-1)),
            KeyId::DOWN => Some(ReviewCommand::edit_select_group(1)),
            KeyId::OEM_OPEN_BRACKETS => Some(ReviewCommand::edit_adjust(-1, shift)),
            KeyId::OEM_CLOSE_BRACKETS => Some(ReviewCommand::edit_adjust(1, shift)),
            KeyId::BACK => Some(ReviewCommand::edit_reset(shift)),
            _ => None,
        }
    }

    /// Rust-only (C8): no command and no action of the user is bound to `key`.
    fn is_free(&self, key: KeyId) -> bool {
        !self.bindings.claims(key) && !self.actions.iter().any(|action| action.key == key)
    }

    /// Rust-only (R5a): `0`-`5` stars, `6`-`9` colour labels, `P` / `X` / `U` flag; with Shift the next photo follows.
    /// A key the user bound to a command or an action keeps that meaning, with or without Shift; the default zoom keys
    /// `D1`-`D4` are the only bindings the rating keys win over.
    fn rating_command(&self, key: KeyId, modifiers: KeyModifiers) -> Option<ReviewCommand> {
        if modifiers != KeyModifiers::NONE && modifiers != KeyModifiers::SHIFT {
            return None;
        }
        let change = rating_change(key)?;
        let mut user = self.bindings;
        for (binding, default) in [
            (&mut user.zoom_actual_size, KeyId::D1),
            (&mut user.click_zoom, KeyId::D2),
            (&mut user.custom_zoom, KeyId::D3),
            (&mut user.fit_width2, KeyId::D4),
        ] {
            if *binding == Some(default) {
                *binding = None;
            }
        }
        if user.claims(key) || self.actions.iter().any(|action| action.key == key) {
            return None;
        }
        ReviewCommand::metadata(&change, modifiers == KeyModifiers::SHIFT)
    }
}

/// Rust-only (R5a): the fixed key table of the Lightroom plan (P-495).
fn rating_change(key: KeyId) -> Option<XmpChange> {
    const STARS: [KeyId; 6] = [KeyId::D0, KeyId::D1, KeyId::D2, KeyId::D3, KeyId::D4, KeyId::D5];
    if let Some(stars) = (0u8..).zip(STARS).find_map(|(stars, k)| (k == key).then_some(stars)) {
        return Rating::new(stars).map(XmpChange::Rating);
    }
    Some(match key {
        KeyId::D6 => XmpChange::Label(Some(Label::Red)),
        KeyId::D7 => XmpChange::Label(Some(Label::Yellow)),
        KeyId::D8 => XmpChange::Label(Some(Label::Green)),
        KeyId::D9 => XmpChange::Label(Some(Label::Blue)),
        KeyId::P => XmpChange::Flag(Flag::Picked),
        KeyId::X => XmpChange::Flag(Flag::Rejected),
        KeyId::U => XmpChange::Flag(Flag::Unflagged),
        _ => return None,
    })
}

/// True for a letter (`A`..`Z`) or digit-row (`D0`..`D9`) key: the keys that make the standard Ctrl chords.
fn is_letter_or_digit(key: KeyId) -> bool {
    (KeyId::D0..=KeyId::D9).contains(&key) || (KeyId::A..=KeyId::Z).contains(&key)
}

/// (deliberate divergence from C#, whose zoom keys are the numpad `Add` / `Subtract` only, so a laptop without a numpad cannot zoom
/// with the keyboard): when a zoom binding is the default numpad key `numpad`, the main-row key `alias` (`=`/`+`, `-`) zooms the same way. The alias is
/// off when the user rebound zoom to something else, and when any other binding already claims the key (the user's own choice wins).
fn main_row_alias(bindings: &Bindings, zoom: Option<KeyId>, numpad: KeyId, alias: KeyId) -> Option<KeyId> {
    (zoom == Some(numpad) && !bindings.claims(alias)).then_some(alias)
}

impl Bindings {
    /// True when `key` is the binding of any fixed command. A review action bound to the key wins anyway (its rule comes first in `try_resolve`).
    fn claims(&self, key: KeyId) -> bool {
        let k = Some(key);
        [
            self.fullscreen,
            self.next_folder,
            self.previous_folder,
            self.first_image,
            self.last_image,
            self.toggle_info_overlay,
            self.zoom_actual_size,
            self.undo,
            self.compare,
            self.recycle,
            self.skip,
            self.toggle_fit,
            self.zoom_in,
            self.zoom_out,
            self.next,
            self.previous,
            self.move_to_folder,
            self.copy_to_folder,
            self.click_zoom,
            self.fit_width,
            self.fit_width2,
            self.fit_height,
            self.toggle_keep_zoom,
            self.open_folder,
            self.custom_zoom,
            self.toggle_capture_member,
            self.refresh,
            self.open_in_default_editor,
            self.rename_file,
        ]
        .contains(&k)
    }
}

/// C# `ParseKey(string?)`: blank or whitespace text is `None`; otherwise `ShortcutKeyName.TryParse`, which also rejects
/// reserved names (`None`, `Escape`, `Tab`, `System`, modifiers, IME), numbers, and comma lists. Never panics.
fn parse_key(text: Option<&str>) -> Option<KeyId> {
    match text {
        Some(t) if !t.trim().is_empty() => try_parse(Some(t)),
        _ => None,
    }
}
