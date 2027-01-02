//! Port of `PhotoReview.App.Shared/Input/ReviewCommand.cs`: the command kinds and the routed command record.
//!
//! The `ReviewCommandType` values are the C# enum's implicit values (0..=31, declaration order). Do not reorder.
//! Values from 32 on are Rust-only (`docs/LIGHTROOM-PLAN.md`): append, never insert.
//! The shortcut routing that produces these commands is `input::shortcut_router`.

use pr_core::metadata::{Flag, Label, Rating, XmpChange};

use crate::input::feature_keys::FeatureKey;
use crate::workspace::strip::GridKey;

/// Rust-only (W4): which workspace panels a [`ReviewCommandType::TogglePanels`] command opens or closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelToggle {
    /// The left and right panel together.
    Sides,
    /// Top bar, side panels and filmstrip.
    All,
    Film,
    Left,
    Right,
    Top,
}

impl PanelToggle {
    /// In the order of [`code`](Self::code).
    const ALL_CODES: [Self; 6] = [Self::Sides, Self::All, Self::Film, Self::Left, Self::Right, Self::Top];

    /// The `action_index` of the command.
    pub const fn code(self) -> i32 {
        match self {
            Self::Sides => 0,
            Self::All => 1,
            Self::Film => 2,
            Self::Left => 3,
            Self::Right => 4,
            Self::Top => 5,
        }
    }

    /// The value behind an `action_index`; `None` out of range.
    pub fn from_code(code: i32) -> Option<Self> {
        Self::ALL_CODES.into_iter().find(|which| which.code() == code)
    }
}

/// The `action_index` values of [`ReviewCommandType::GridMove`], in order.
const GRID_KEYS: [GridKey; 6] = [
    GridKey::Left,
    GridKey::Right,
    GridKey::Up,
    GridKey::Down,
    GridKey::PageUp,
    GridKey::PageDown,
];

/// C# `ReviewCommandType`. Variant order = C# declaration order = implicit values 0..=31.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ReviewCommandType {
    Fullscreen = 0,
    ExitFullscreen = 1,
    Close = 2,
    NextFolder = 3,
    PreviousFolder = 4,
    FirstImage = 5,
    LastImage = 6,
    Undo = 7,
    ToggleCompare = 8,
    RunAction = 9,
    Recycle = 10,
    Skip = 11,
    ToggleFit = 12,
    ZoomIn = 13,
    ZoomOut = 14,
    ZoomActualSize = 15,
    ToggleInfoOverlay = 16,
    Next = 17,
    Previous = 18,
    MoveToFolder = 19,
    CopyToFolder = 20,
    ClickZoom = 21,
    FitWidth = 22,
    FitHeight = 23,
    ToggleKeepZoom = 24,
    OpenFolder = 25,
    CustomZoom = 26,
    ToggleCaptureMember = 27,
    FitWidth2 = 28,
    Refresh = 29,
    /// W9-E7 (FEAT-EXTERNAL-EDITORS): sends the current photo to the default external editor.
    OpenInDefaultEditor = 30,
    /// FEAT-RENAME: F2 or Win32 context-menu command.
    RenameFile = 31,
    /// Rust-only (R5a): `action_index` is the number of stars.
    SetRating = 32,
    /// Rust-only (R5a): `action_index` is the `xmpDM:pick` value (1 pick, -1 reject, 0 no flag).
    SetFlag = 33,
    /// Rust-only (R5a): `action_index` is 0 red, 1 yellow, 2 green, 3 blue.
    SetLabel = 34,
    /// Rust-only (L8): puts the photo in the Quick Collection, or takes it out.
    ToggleQuickCollection = 35,
    /// Rust-only (C8): marks the photo for the next survey, or takes the mark away.
    MarkForSurvey = 36,
    /// Rust-only (C8): opens the survey, or closes the open one.
    ToggleSurvey = 37,
    /// Rust-only (C8): selects the previous survey cell.
    SurveyPrevious = 38,
    /// Rust-only (C8): selects the next survey cell.
    SurveyNext = 39,
    /// Rust-only (C8): takes the selected cell out of the survey (no disk change).
    SurveyDrop = 40,
    /// Rust-only (E6): exports the current photo as a JPEG.
    ExportJpeg = 41,
    /// Rust-only (E4): opens or closes edit mode.
    ToggleEdit = 42,
    /// Rust-only (E4): `action_index` is -1 (the parameter above) or 1 (below); `force_picker` = Shift, the group
    /// above or below.
    EditSelect = 43,
    /// Rust-only (E4): `action_index` is -1 (less) or 1 (more); `force_picker` = Shift, the large step. -2 and 2 are the
    /// fine step (Ctrl+Shift).
    EditAdjust = 44,
    /// Rust-only (E4): resets the parameter; `force_picker` = Shift, all of them.
    EditReset = 45,
    /// Rust-only (W4): the workspace grid.
    ShowGrid = 46,
    /// Rust-only (W4): one photo, Library.
    ShowLoupe = 47,
    /// Rust-only (W4): the Develop module.
    ShowDevelop = 48,
    /// Rust-only (W4): Compare for two photos that are not a pair.
    TwoPhotoView = 49,
    /// Rust-only (W4): `action_index` is [`PanelToggle::code`].
    TogglePanels = 50,
    /// Rust-only (W4): a grid key; `action_index` 0 left, 1 right, 2 up, 3 down, 4 page up, 5 page down.
    GridMove = 51,
    /// Rust-only (W4): `action_index` -1 smaller, 1 larger thumbnails.
    CellSize = 52,
    /// Rust-only (W4): Esc in the workspace; never closes the window.
    WorkspaceEscape = 53,
    /// Rust-only (W4): Fit or 100 % at the pointer.
    ZoomToggleActual = 54,
    /// Rust-only (W4): the filter bar (does nothing before W11).
    ToggleFilterBar = 55,
    /// Rust-only (W4): the unedited photo (does nothing before W10).
    ToggleBeforeAfter = 56,
    /// Rust-only (W4): the crop frame (does nothing before W15).
    ToggleCrop = 57,
    /// Rust-only (W4): copies the edit of the photo.
    CopyEdits = 58,
    /// Rust-only (W4): pastes the copied edit.
    PasteEdits = 59,
    /// Rust-only (W4): takes back the last edit step of the photo; never a file action.
    EditUndo = 60,
    /// Rust-only (multi-select): Ctrl+A, every photo of the shown list.
    SelectAll = 61,
    /// Rust-only: brings back the edit step the last undo or jump left.
    EditRedo = 62,
    /// Rust-only: turns the photo by `action_index` quarter turns, -1 left or 1 right.
    EditTurn = 63,
    /// Rust-only: asks for keywords to add to the photo or the selection.
    AddKeywords = 64,
    /// Rust-only: a key of the open mask tool; `action_index` 0 deletes the selected mask or spot, 1 shows or hides the
    /// overlay, 2 says why the recycle key does nothing, 3 and 4 make the selected spot smaller and larger.
    MaskKey = 65,
    /// Rust-only: sets the texts of the metadata template on the photo or the selection.
    ApplyMetadataTemplate = 66,
    /// Rust-only: a key of the open guided upright tool; `action_index` 0 takes the last line away, 1 is "Done", 2 is a
    /// refused rating key.
    GuideKey = 67,
    /// Rust-only: the recycle key while a point of the tone curve is selected; it takes that point away.
    CurveDelete = 68,
    /// Rust-only: light and colour from the photo itself, of the photo in Develop or of the selection.
    AutoTone = 69,
    /// Rust-only: opens or closes the spot tool of the workspace Develop.
    ToggleSpot = 70,
    /// Rust-only: a key of a feature; `action_index` is the [`FeatureKey`] code.
    Feature = 71,
    /// Rust-only: a fixed key of the application; `action_index` 0 lists the keys, 1 opens Settings.
    AppKey = 72,
}

impl ReviewCommandType {
    /// Rust-only: the command exists in Basic mode (the C# commands). No wildcard arm: a new command does not build
    /// until it is put on one side.
    pub const fn available_in_basic_mode(self) -> bool {
        match self {
            Self::Fullscreen
            | Self::ExitFullscreen
            | Self::Close
            | Self::NextFolder
            | Self::PreviousFolder
            | Self::FirstImage
            | Self::LastImage
            | Self::Undo
            | Self::ToggleCompare
            | Self::RunAction
            | Self::Recycle
            | Self::Skip
            | Self::ToggleFit
            | Self::ZoomIn
            | Self::ZoomOut
            | Self::ZoomActualSize
            | Self::ToggleInfoOverlay
            | Self::Next
            | Self::Previous
            | Self::MoveToFolder
            | Self::CopyToFolder
            | Self::ClickZoom
            | Self::FitWidth
            | Self::FitHeight
            | Self::ToggleKeepZoom
            | Self::OpenFolder
            | Self::CustomZoom
            | Self::ToggleCaptureMember
            | Self::FitWidth2
            | Self::Refresh
            | Self::OpenInDefaultEditor
            | Self::RenameFile => true,
            Self::SetRating
            | Self::SetFlag
            | Self::SetLabel
            | Self::ToggleQuickCollection
            | Self::MarkForSurvey
            | Self::ToggleSurvey
            | Self::SurveyPrevious
            | Self::SurveyNext
            | Self::SurveyDrop
            | Self::ExportJpeg
            | Self::ToggleEdit
            | Self::EditSelect
            | Self::EditAdjust
            | Self::EditReset
            | Self::ShowGrid
            | Self::ShowLoupe
            | Self::ShowDevelop
            | Self::TwoPhotoView
            | Self::TogglePanels
            | Self::GridMove
            | Self::CellSize
            | Self::WorkspaceEscape
            | Self::ZoomToggleActual
            | Self::ToggleFilterBar
            | Self::ToggleBeforeAfter
            | Self::ToggleCrop
            | Self::CopyEdits
            | Self::PasteEdits
            | Self::EditUndo
            | Self::SelectAll
            | Self::EditRedo
            | Self::EditTurn
            | Self::AddKeywords
            | Self::MaskKey
            | Self::ApplyMetadataTemplate
            | Self::GuideKey
            | Self::CurveDelete
            | Self::AutoTone
            | Self::ToggleSpot
            | Self::Feature
            | Self::AppKey => false,
        }
    }

    /// C# `IgnoresAutoRepeat(this ReviewCommandType)` (`ReviewCommandTypeExtensions`). True for these 16 C# kinds:
    /// Recycle, RunAction, Undo, MoveToFolder, CopyToFolder, ToggleInfoOverlay, Fullscreen, ToggleCompare, ClickZoom,
    /// ToggleKeepZoom, OpenFolder, CustomZoom, ToggleCaptureMember, Refresh, OpenInDefaultEditor, RenameFile; and for the
    /// Rust-only SetRating, SetFlag, SetLabel, ToggleQuickCollection, MarkForSurvey, ToggleSurvey, SurveyPrevious,
    /// SurveyNext, SurveyDrop, ExportJpeg, ToggleEdit, EditSelect, EditReset, EditTurn, AddKeywords, MaskKey, ApplyMetadataTemplate, GuideKey, CurveDelete, AutoTone, ToggleSpot, AppKey, and every workspace
    /// command except GridMove and CellSize. Every other kind is false, EditAdjust included (`[` and `]` repeat).
    pub fn ignores_auto_repeat(self) -> bool {
        matches!(
            self,
            Self::Recycle
                | Self::RunAction
                | Self::Undo
                | Self::MoveToFolder
                | Self::CopyToFolder
                | Self::ToggleInfoOverlay
                | Self::Fullscreen
                | Self::ToggleCompare
                | Self::ClickZoom
                | Self::ToggleKeepZoom
                | Self::OpenFolder
                | Self::CustomZoom
                | Self::ToggleCaptureMember
                | Self::Refresh
                | Self::OpenInDefaultEditor
                | Self::RenameFile
                | Self::SetRating
                | Self::SetFlag
                | Self::SetLabel
                | Self::ToggleQuickCollection
                | Self::MarkForSurvey
                | Self::ToggleSurvey
                | Self::SurveyPrevious
                | Self::SurveyNext
                | Self::SurveyDrop
                | Self::ExportJpeg
                | Self::ToggleEdit
                | Self::EditSelect
                | Self::EditReset
                | Self::ShowGrid
                | Self::ShowLoupe
                | Self::ShowDevelop
                | Self::TwoPhotoView
                | Self::TogglePanels
                | Self::WorkspaceEscape
                | Self::ZoomToggleActual
                | Self::ToggleFilterBar
                | Self::ToggleBeforeAfter
                | Self::ToggleCrop
                | Self::CopyEdits
                | Self::PasteEdits
                | Self::EditUndo
                | Self::SelectAll
                | Self::EditRedo
                | Self::EditTurn
                | Self::AddKeywords
                | Self::MaskKey
                | Self::ApplyMetadataTemplate
                | Self::GuideKey
                | Self::CurveDelete
                | Self::AutoTone
                | Self::ToggleSpot
                | Self::Feature
                | Self::AppKey
        )
    }

    /// Rust-only (W4): the command changes, marks or sends away the selected photo. In the workspace grid it runs only
    /// while the selected cell is on screen.
    pub fn acts_on_selection(self) -> bool {
        matches!(
            self,
            Self::RunAction
                | Self::Recycle
                | Self::MoveToFolder
                | Self::CopyToFolder
                | Self::RenameFile
                | Self::SetRating
                | Self::SetFlag
                | Self::SetLabel
                | Self::ToggleQuickCollection
                | Self::MarkForSurvey
                | Self::ExportJpeg
                | Self::OpenInDefaultEditor
                | Self::ToggleCaptureMember
                | Self::AddKeywords
                | Self::ApplyMetadataTemplate
        )
    }

    /// Rust-only (multi-select): with a selection the command is about all of it. The survey mark and the RAW/JPEG
    /// toggle stay about the current photo.
    pub fn takes_selection(self) -> bool {
        self.acts_on_selection() && !matches!(self, Self::MarkForSurvey | Self::ToggleCaptureMember)
    }
}

/// C# `ReviewCommand` (`readonly record struct`, positional `(ReviewCommandType Type, int ActionIndex = -1, bool ForcePicker = false)`).
///
/// Construct with [`ReviewCommand::new`] or one of the constants. There is deliberately no `Default`: C# `default(ReviewCommand)`
/// has `ActionIndex == 0`, while the ordinary constructor has `-1`, and the two must not be mixed up silently.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReviewCommand {
    pub kind: ReviewCommandType,
    /// `ActionIndex`: `-1` unless the command is `RunAction` (or carries the value of a Rust-only metadata command).
    pub action_index: i32,
    /// `ForcePicker`: "Move to / Copy to" pressed with Shift (always open the folder picker). On a Rust-only metadata
    /// command: Shift, "then show the next photo".
    pub force_picker: bool,
}

impl ReviewCommand {
    /// C# `new ReviewCommand(type)`: `action_index = -1`, `force_picker = false`.
    pub const fn new(kind: ReviewCommandType) -> Self {
        Self {
            kind,
            action_index: -1,
            force_picker: false,
        }
    }

    /// C# `ReviewCommand.Action(int index)`: `RunAction` with `action_index = index`.
    pub fn action(index: i32) -> Self {
        Self {
            kind: ReviewCommandType::RunAction,
            action_index: index,
            force_picker: false,
        }
    }

    /// C# `ReviewCommand.MoveToFolder(bool forcePicker)`.
    pub fn move_to_folder(force_picker: bool) -> Self {
        Self {
            force_picker,
            ..Self::new(ReviewCommandType::MoveToFolder)
        }
    }

    /// C# `ReviewCommand.CopyToFolder(bool forcePicker)`.
    pub fn copy_to_folder(force_picker: bool) -> Self {
        Self {
            force_picker,
            ..Self::new(ReviewCommandType::CopyToFolder)
        }
    }

    /// Rust-only: a key of a feature.
    pub fn feature(key: FeatureKey) -> Self {
        Self {
            action_index: key.code(),
            ..Self::new(ReviewCommandType::Feature)
        }
    }

    /// The key of a `Feature` command; `None` for every other command and a value out of range.
    pub fn feature_key(self) -> Option<FeatureKey> {
        if self.kind != ReviewCommandType::Feature {
            return None;
        }
        FeatureKey::from_code(self.action_index)
    }

    /// [`ReviewCommandType::ignores_auto_repeat`], except for the feature keys that repeat.
    pub fn ignores_auto_repeat(self) -> bool {
        self.kind.ignores_auto_repeat() && !self.feature_key().is_some_and(FeatureKey::repeats)
    }

    /// Rust-only (R5a): a rating, flag or colour-label key; `advance` = show the next photo afterwards. `None` for a
    /// custom label, keywords and texts, which no such key sets.
    pub fn metadata(change: &XmpChange, advance: bool) -> Option<Self> {
        let (kind, action_index) = match change {
            XmpChange::Rating(rating) => (ReviewCommandType::SetRating, i32::from(rating.stars())),
            XmpChange::Flag(flag) => (
                ReviewCommandType::SetFlag,
                match flag {
                    Flag::Picked => 1,
                    Flag::Rejected => -1,
                    Flag::Unflagged => 0,
                },
            ),
            XmpChange::Label(label) => (
                ReviewCommandType::SetLabel,
                match label {
                    Some(Label::Red) => 0,
                    Some(Label::Yellow) => 1,
                    Some(Label::Green) => 2,
                    Some(Label::Blue) => 3,
                    Some(Label::Custom(_)) | None => return None,
                },
            ),
            XmpChange::Keywords(_) | XmpChange::Text(_) => return None,
        };
        Some(Self {
            kind,
            action_index,
            force_picker: advance,
        })
    }

    /// Rust-only (R5a): what a metadata command changes and whether the next photo follows; `None` for every other
    /// command and for a value out of range.
    pub fn metadata_change(self) -> Option<(XmpChange, bool)> {
        let change = match (self.kind, self.action_index) {
            (ReviewCommandType::SetRating, stars) => XmpChange::Rating(Rating::new(u8::try_from(stars).ok()?)?),
            (ReviewCommandType::SetFlag, 1) => XmpChange::Flag(Flag::Picked),
            (ReviewCommandType::SetFlag, -1) => XmpChange::Flag(Flag::Rejected),
            (ReviewCommandType::SetFlag, 0) => XmpChange::Flag(Flag::Unflagged),
            (ReviewCommandType::SetLabel, 0) => XmpChange::Label(Some(Label::Red)),
            (ReviewCommandType::SetLabel, 1) => XmpChange::Label(Some(Label::Yellow)),
            (ReviewCommandType::SetLabel, 2) => XmpChange::Label(Some(Label::Green)),
            (ReviewCommandType::SetLabel, 3) => XmpChange::Label(Some(Label::Blue)),
            _ => return None,
        };
        Some((change, self.force_picker))
    }

    /// Rust-only (E4): chooses the parameter above (-1) or below (1).
    pub fn edit_select(delta: i32) -> Self {
        Self {
            action_index: delta,
            ..Self::new(ReviewCommandType::EditSelect)
        }
    }

    /// Rust-only: chooses the first parameter of the group above (-1) or below (1).
    pub fn edit_select_group(delta: i32) -> Self {
        Self {
            force_picker: true,
            ..Self::edit_select(delta)
        }
    }

    /// Rust-only (E4): one step down (-1) or up (1) of the chosen parameter; `large` = the Shift step.
    pub fn edit_adjust(delta: i32, large: bool) -> Self {
        Self {
            action_index: delta,
            force_picker: large,
            ..Self::new(ReviewCommandType::EditAdjust)
        }
    }

    /// Rust-only: the smallest step down (-1) or up (1) of the chosen parameter.
    pub fn edit_adjust_fine(delta: i32) -> Self {
        Self::edit_adjust(delta.signum() * 2, false)
    }

    /// Rust-only (E4): resets the chosen parameter, or all of them.
    pub fn edit_reset(all: bool) -> Self {
        Self {
            force_picker: all,
            ..Self::new(ReviewCommandType::EditReset)
        }
    }

    /// Rust-only: a quarter turn left (-1) or right (1).
    pub fn edit_turn(turns: i32) -> Self {
        Self {
            action_index: turns,
            ..Self::new(ReviewCommandType::EditTurn)
        }
    }

    /// Rust-only (W4): a grid key.
    pub fn grid_move(key: GridKey) -> Self {
        let action_index = match key {
            GridKey::Left => 0,
            GridKey::Right => 1,
            GridKey::Up => 2,
            GridKey::Down => 3,
            GridKey::PageUp => 4,
            GridKey::PageDown => 5,
        };
        Self {
            action_index,
            ..Self::new(ReviewCommandType::GridMove)
        }
    }

    /// Rust-only (W4): the key of a `GridMove`; `None` for every other command and a value out of range.
    pub fn grid_key(self) -> Option<GridKey> {
        if self.kind != ReviewCommandType::GridMove {
            return None;
        }
        usize::try_from(self.action_index)
            .ok()
            .and_then(|at| GRID_KEYS.get(at).copied())
    }

    /// Rust-only (W4): smaller (-1) or larger (1) thumbnails.
    pub fn cell_size(delta: i32) -> Self {
        Self {
            action_index: delta,
            ..Self::new(ReviewCommandType::CellSize)
        }
    }

    /// Rust-only (W4): opens or closes workspace panels.
    pub fn toggle_panels(which: PanelToggle) -> Self {
        Self {
            action_index: which.code(),
            ..Self::new(ReviewCommandType::TogglePanels)
        }
    }

    // The C# static properties (`ReviewCommand.Fullscreen`, ...): each is `new(kind)`. Associated constants, not functions.
    pub const FULLSCREEN: Self = Self::new(ReviewCommandType::Fullscreen);
    pub const EXIT_FULLSCREEN: Self = Self::new(ReviewCommandType::ExitFullscreen);
    pub const CLOSE: Self = Self::new(ReviewCommandType::Close);
    pub const NEXT_FOLDER: Self = Self::new(ReviewCommandType::NextFolder);
    pub const PREVIOUS_FOLDER: Self = Self::new(ReviewCommandType::PreviousFolder);
    pub const FIRST_IMAGE: Self = Self::new(ReviewCommandType::FirstImage);
    pub const LAST_IMAGE: Self = Self::new(ReviewCommandType::LastImage);
    pub const UNDO: Self = Self::new(ReviewCommandType::Undo);
    pub const TOGGLE_COMPARE: Self = Self::new(ReviewCommandType::ToggleCompare);
    pub const RECYCLE: Self = Self::new(ReviewCommandType::Recycle);
    pub const SKIP: Self = Self::new(ReviewCommandType::Skip);
    pub const TOGGLE_FIT: Self = Self::new(ReviewCommandType::ToggleFit);
    pub const ZOOM_IN: Self = Self::new(ReviewCommandType::ZoomIn);
    pub const ZOOM_OUT: Self = Self::new(ReviewCommandType::ZoomOut);
    pub const ZOOM_ACTUAL_SIZE: Self = Self::new(ReviewCommandType::ZoomActualSize);
    pub const TOGGLE_INFO_OVERLAY: Self = Self::new(ReviewCommandType::ToggleInfoOverlay);
    pub const NEXT: Self = Self::new(ReviewCommandType::Next);
    pub const PREVIOUS: Self = Self::new(ReviewCommandType::Previous);
    pub const CLICK_ZOOM: Self = Self::new(ReviewCommandType::ClickZoom);
    pub const FIT_WIDTH: Self = Self::new(ReviewCommandType::FitWidth);
    pub const FIT_HEIGHT: Self = Self::new(ReviewCommandType::FitHeight);
    pub const TOGGLE_KEEP_ZOOM: Self = Self::new(ReviewCommandType::ToggleKeepZoom);
    pub const OPEN_FOLDER: Self = Self::new(ReviewCommandType::OpenFolder);
    pub const CUSTOM_ZOOM: Self = Self::new(ReviewCommandType::CustomZoom);
    pub const TOGGLE_CAPTURE_MEMBER: Self = Self::new(ReviewCommandType::ToggleCaptureMember);
    pub const FIT_WIDTH2: Self = Self::new(ReviewCommandType::FitWidth2);
    pub const REFRESH: Self = Self::new(ReviewCommandType::Refresh);
    /// W9-E7: C# `ReviewCommand.OpenInDefaultEditor`.
    pub const OPEN_IN_DEFAULT_EDITOR: Self = Self::new(ReviewCommandType::OpenInDefaultEditor);
    /// FEAT-RENAME command shared by F2 and the Win32 menu.
    pub const RENAME_FILE: Self = Self::new(ReviewCommandType::RenameFile);
    /// Rust-only (L8): the `B` key.
    pub const TOGGLE_QUICK_COLLECTION: Self = Self::new(ReviewCommandType::ToggleQuickCollection);
    pub const MARK_FOR_SURVEY: Self = Self::new(ReviewCommandType::MarkForSurvey);
    pub const TOGGLE_SURVEY: Self = Self::new(ReviewCommandType::ToggleSurvey);
    pub const SURVEY_PREVIOUS: Self = Self::new(ReviewCommandType::SurveyPrevious);
    pub const SURVEY_NEXT: Self = Self::new(ReviewCommandType::SurveyNext);
    pub const SURVEY_DROP: Self = Self::new(ReviewCommandType::SurveyDrop);
    /// Rust-only (E6): Ctrl+E and the right-click menu.
    pub const EXPORT_JPEG: Self = Self::new(ReviewCommandType::ExportJpeg);
    /// Rust-only (E4).
    pub const TOGGLE_EDIT: Self = Self::new(ReviewCommandType::ToggleEdit);
    // Rust-only (W4).
    pub const SHOW_GRID: Self = Self::new(ReviewCommandType::ShowGrid);
    pub const SHOW_LOUPE: Self = Self::new(ReviewCommandType::ShowLoupe);
    pub const SHOW_DEVELOP: Self = Self::new(ReviewCommandType::ShowDevelop);
    pub const TWO_PHOTO_VIEW: Self = Self::new(ReviewCommandType::TwoPhotoView);
    pub const WORKSPACE_ESCAPE: Self = Self::new(ReviewCommandType::WorkspaceEscape);
    pub const ZOOM_TOGGLE_ACTUAL: Self = Self::new(ReviewCommandType::ZoomToggleActual);
    pub const TOGGLE_FILTER_BAR: Self = Self::new(ReviewCommandType::ToggleFilterBar);
    pub const TOGGLE_BEFORE_AFTER: Self = Self::new(ReviewCommandType::ToggleBeforeAfter);
    pub const TOGGLE_CROP: Self = Self::new(ReviewCommandType::ToggleCrop);
    pub const COPY_EDITS: Self = Self::new(ReviewCommandType::CopyEdits);
    pub const PASTE_EDITS: Self = Self::new(ReviewCommandType::PasteEdits);
    /// Rust-only: Ctrl+U in the workspace.
    pub const AUTO_TONE: Self = Self::new(ReviewCommandType::AutoTone);
    /// Rust-only: Q in the workspace Develop.
    pub const TOGGLE_SPOT: Self = Self::new(ReviewCommandType::ToggleSpot);
    pub const EDIT_UNDO: Self = Self::new(ReviewCommandType::EditUndo);
    pub const SELECT_ALL: Self = Self::new(ReviewCommandType::SelectAll);
    pub const EDIT_REDO: Self = Self::new(ReviewCommandType::EditRedo);
    /// Rust-only: Ctrl+K.
    pub const ADD_KEYWORDS: Self = Self::new(ReviewCommandType::AddKeywords);
    /// Rust-only: no key is bound; the right-click menu runs it.
    pub const APPLY_METADATA_TEMPLATE: Self = Self::new(ReviewCommandType::ApplyMetadataTemplate);
    // Rust-only: the keys of the open mask tool.
    pub const MASK_DELETE: Self = Self::mask_key(0);
    pub const MASK_OVERLAY: Self = Self::mask_key(1);
    pub const MASK_NO_RECYCLE: Self = Self::mask_key(2);
    pub const MASK_SMALLER: Self = Self::mask_key(3);
    pub const MASK_LARGER: Self = Self::mask_key(4);
    pub const MASK_ERASE: Self = Self::mask_key(5);
    pub const MASK_NO_RATING: Self = Self::mask_key(6);
    // Rust-only: the keys of the open guided upright tool.
    pub const GUIDE_DELETE: Self = Self::guide_key(0);
    pub const GUIDE_DONE: Self = Self::guide_key(1);
    pub const GUIDE_NO_RATING: Self = Self::guide_key(2);

    /// Rust-only: F1, the list of the keys.
    pub const SHORTCUT_HELP: Self = Self::app_key(0);
    /// Rust-only: Ctrl+comma.
    pub const SHOW_SETTINGS: Self = Self::app_key(1);
    /// Rust-only: a rating, flag or label key while rating is off. It changes nothing and says where to turn it on.
    pub const RATING_OFF_HINT: Self = Self::new(ReviewCommandType::SetRating);

    const fn app_key(action_index: i32) -> Self {
        Self {
            kind: ReviewCommandType::AppKey,
            action_index,
            force_picker: false,
        }
    }

    // Rust-only: the recycle key while a point of the tone curve is selected.
    pub const CURVE_DELETE: Self = Self::new(ReviewCommandType::CurveDelete);

    const fn guide_key(action_index: i32) -> Self {
        Self {
            kind: ReviewCommandType::GuideKey,
            action_index,
            force_picker: false,
        }
    }

    const fn mask_key(action_index: i32) -> Self {
        Self {
            kind: ReviewCommandType::MaskKey,
            action_index,
            force_picker: false,
        }
    }
}
