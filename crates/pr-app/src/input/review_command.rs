//! Port of `PhotoReview.App.Shared/Input/ReviewCommand.cs`: the command kinds and the routed command record.
//!
//! The `ReviewCommandType` values are the C# enum's implicit values (0..=31, declaration order). Do not reorder.
//! Values from 32 on are Rust-only (`docs/LIGHTROOM-PLAN.md`): append, never insert.
//! The shortcut routing that produces these commands is `input::shortcut_router`.

use pr_core::metadata::{Flag, Label, Rating, XmpChange};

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
    /// Rust-only (E4): `action_index` is -1 (the parameter above) or 1 (below).
    EditSelect = 43,
    /// Rust-only (E4): `action_index` is -1 (less) or 1 (more); `force_picker` = Shift, the large step.
    EditAdjust = 44,
    /// Rust-only (E4): resets the parameter; `force_picker` = Shift, all of them.
    EditReset = 45,
}

impl ReviewCommandType {
    /// C# `IgnoresAutoRepeat(this ReviewCommandType)` (`ReviewCommandTypeExtensions`). True for these 16 C# kinds:
    /// Recycle, RunAction, Undo, MoveToFolder, CopyToFolder, ToggleInfoOverlay, Fullscreen, ToggleCompare, ClickZoom,
    /// ToggleKeepZoom, OpenFolder, CustomZoom, ToggleCaptureMember, Refresh, OpenInDefaultEditor, RenameFile; and for the
    /// Rust-only SetRating, SetFlag, SetLabel, ToggleQuickCollection, MarkForSurvey, ToggleSurvey, SurveyPrevious,
    /// SurveyNext, SurveyDrop, ExportJpeg, ToggleEdit, EditSelect, EditReset. Every other kind is false, EditAdjust
    /// included (`[` and `]` repeat).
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
        )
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

    /// Rust-only (R5a): a rating, flag or colour-label key; `advance` = show the next photo afterwards. `None` for a
    /// custom label, which no key sets.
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

    /// Rust-only (E4): one step down (-1) or up (1) of the chosen parameter; `large` = the Shift step.
    pub fn edit_adjust(delta: i32, large: bool) -> Self {
        Self {
            action_index: delta,
            force_picker: large,
            ..Self::new(ReviewCommandType::EditAdjust)
        }
    }

    /// Rust-only (E4): resets the chosen parameter, or all of them.
    pub fn edit_reset(all: bool) -> Self {
        Self {
            force_picker: all,
            ..Self::new(ReviewCommandType::EditReset)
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
}
