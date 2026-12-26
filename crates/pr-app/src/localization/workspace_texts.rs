//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the texts of the workspace layout, in English and Vietnamese, in a
//! table of their own beside [`feature_texts`](super::feature_texts).

use pr_core::edit::local::MAX_SPOTS;

use crate::coordinators::folder_load::state::ListReport;

/// One text of the workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceText {
    /// Ctrl+Z in Develop with an empty edit history.
    NothingToUndo,
    /// Ctrl+Y in Develop with nothing to redo.
    NothingToRedo,
    PanelHistory,
    /// The oldest state of the history.
    HistoryStart,
    /// A history step that changed more than one value.
    HistorySeveral,
    ModuleLibrary,
    ModuleDevelop,
    ViewLoupe,
    ViewCompare,
    ViewSurvey,
    ViewGrid,
    /// The layout switch while Classic is on.
    SwitchToWorkspace,
    /// The layout switch while the workspace is on.
    SwitchToClassic,
    PanelDetails,
    PanelDevelop,
    PanelCurve,
    PanelGeometry,
    /// A quarter turn: the button, the menu entry and the history step.
    RotateLeft,
    RotateRight,
    /// A history step that turned the photo upside down.
    Rotate180,
    PanelNavigator,
    PanelHistogram,
    HistogramNote,
    PanelFolders,
    ListingFolders,
    PanelCollections,
    NewCollection,
    RenameCollection,
    DeleteCollection,
    QuickCollection,
    PanelPresets,
    SavePreset,
    CopyEdits,
    PasteEdits,
    PanelRating,
    TurnOnRatings,
    PanelFilters,
    FilterStars,
    FilterFlag,
    FilterLabel,
    FilterCamera,
    FilterLens,
    FilterIso,
    ClearFilters,
    ReadPhotoDetails,
    NoMatch,
    SortBy,
    SortAscending,
    SortDescending,
    Export,
    ResetAll,
    BeforeAfter,
    ZoomFit,
    ZoomActual,
    ZoomIn,
    ZoomOut,
    ThumbnailSize,
    /// The status line while Before/After shows the unedited photo.
    BeforeShown,
    /// The button that opens the crop frame.
    Crop,
    KeepRatio,
    /// The status line when a command for one photo is refused.
    NotWithSelection,
    PanelColourMix,
    MixHue,
    MixSaturation,
    MixLuminance,
    PanelSharpness,
    /// The note of the sharpness panel.
    JudgeAtActualSize,
    PanelEffects,
    PanelLens,
    PanelVersions,
    SaveVersion,
    ReplaceVersion,
    RenameVersion,
    DeleteVersion,
    VersionName,
    VersionUnreadable,
    VersionsNotRead,
    TooManyVersions,
    NoRoomForVersions,
    VersionGone,
    VersionMasksUnreadable,
    ExportVersion,
    ExportAllVersions,
    /// The button that shows a collection from all its folders.
    OpenAll,
    /// Reads that list again.
    RunAgain,
    /// From that list back to the folder shown before.
    BackToFolder,
    /// A command for files or a folder while a list is shown.
    NotInList,
    /// An Undo in a list brought back a photo the list does not hold.
    UndoLeavesList,
    /// The panel of the local adjustments.
    PanelMasks,
    AddLinear,
    AddRadial,
    /// The button that adds a brush mask.
    AddBrush,
    BrushErase,
    BrushSize,
    BrushSoftness,
    BrushFlow,
    /// The status line when the photo takes no more painting.
    BrushFull,
    /// The check of a mask that is applied.
    MaskOn,
    MaskDelete,
    MaskInvert,
    MaskFeather,
    MaskShowOverlay,
    MaskDone,
    MasksFull,
    /// The recycle key while the mask tool is open.
    MaskNoRecycle,
    /// The recycle key while the spot tool is open.
    SpotNoRecycle,
    RemoveNoRecycle,
    /// A rating, flag or label key while the mask or spot tool is open.
    MaskNoRating,
    /// The button of the neutral point picker.
    PickNeutral,
    /// The status line while the picker waits for a click.
    PickNeutralHint,
    NeutralTooDark,
    NeutralClipped,
    /// The clicked spot could not be read.
    NeutralUnreadable,
    /// A history step that changed the masks.
    LocalEdit,
    /// The header of the panel of the spot tool.
    PanelRetouch,
    /// The button of the spot tool.
    SpotTool,
    /// Its tooltip: what it can and cannot do.
    SpotToolTip,
    /// The line under the button while the spot tool is open.
    SpotHint,
    SpotHeal,
    SpotClone,
    SpotOpacity,
    /// The slider of the radius of a spot.
    SpotSize,
    SpotShowRings,
    SpotsFull,
    SpotNoSource,
    /// A history step that changed the spots.
    SpotRemoval,
    /// The button of the spot tool that proposes blemishes, and the line under it.
    BlemishFind,
    BlemishFindHint,
    /// Stops a running search or heal.
    BlemishCancel,
    BlemishDiscard,
    BlemishChooseNone,
    BlemishChooseAll,
    BlemishSensitivity,
    /// The line while there are proposals.
    BlemishCheckRings,
    BlemishMoles,
    BlemishNone,
    BlemishNotFull,
    BlemishFailed,
    /// The portrait brush buttons of the Retouch panel, the first with its tooltip.
    SoftSkin,
    SoftSkinTip,
    WhitenTeeth,
    BrightenEyes,
    RedEye,
    /// The line of the Retouch panel while a portrait brush is selected.
    PortraitHint,
    /// The button and menu entry that set light and colour from the photo.
    AutoTone,
    /// The button that sets the white balance from the photo.
    AutoBalance,
    /// The menu entry of Auto with several photos selected.
    AutoSelected,
    /// Auto found no grey to balance from.
    AutoNoGrey,
    /// Auto could not read the pixels.
    AutoUnreadable,
}

impl WorkspaceText {
    /// Every text.
    pub const ALL: &[Self] = &[
        Self::NothingToUndo,
        Self::NothingToRedo,
        Self::PanelHistory,
        Self::HistoryStart,
        Self::HistorySeveral,
        Self::ModuleLibrary,
        Self::ModuleDevelop,
        Self::ViewLoupe,
        Self::ViewCompare,
        Self::ViewSurvey,
        Self::ViewGrid,
        Self::SwitchToWorkspace,
        Self::SwitchToClassic,
        Self::PanelDetails,
        Self::PanelDevelop,
        Self::PanelCurve,
        Self::PanelGeometry,
        Self::RotateLeft,
        Self::RotateRight,
        Self::Rotate180,
        Self::PanelNavigator,
        Self::PanelHistogram,
        Self::HistogramNote,
        Self::PanelFolders,
        Self::ListingFolders,
        Self::PanelCollections,
        Self::NewCollection,
        Self::RenameCollection,
        Self::DeleteCollection,
        Self::QuickCollection,
        Self::PanelPresets,
        Self::SavePreset,
        Self::CopyEdits,
        Self::PasteEdits,
        Self::PanelRating,
        Self::TurnOnRatings,
        Self::PanelFilters,
        Self::FilterStars,
        Self::FilterFlag,
        Self::FilterLabel,
        Self::FilterCamera,
        Self::FilterLens,
        Self::FilterIso,
        Self::ClearFilters,
        Self::ReadPhotoDetails,
        Self::NoMatch,
        Self::SortBy,
        Self::SortAscending,
        Self::SortDescending,
        Self::Export,
        Self::ResetAll,
        Self::BeforeAfter,
        Self::ZoomFit,
        Self::ZoomActual,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ThumbnailSize,
        Self::BeforeShown,
        Self::Crop,
        Self::KeepRatio,
        Self::NotWithSelection,
        Self::PanelColourMix,
        Self::MixHue,
        Self::MixSaturation,
        Self::MixLuminance,
        Self::PanelSharpness,
        Self::JudgeAtActualSize,
        Self::PanelEffects,
        Self::PanelLens,
        Self::PanelVersions,
        Self::SaveVersion,
        Self::ReplaceVersion,
        Self::RenameVersion,
        Self::DeleteVersion,
        Self::VersionName,
        Self::VersionUnreadable,
        Self::VersionsNotRead,
        Self::TooManyVersions,
        Self::NoRoomForVersions,
        Self::VersionGone,
        Self::VersionMasksUnreadable,
        Self::ExportVersion,
        Self::ExportAllVersions,
        Self::OpenAll,
        Self::RunAgain,
        Self::BackToFolder,
        Self::NotInList,
        Self::UndoLeavesList,
        Self::PanelMasks,
        Self::AddLinear,
        Self::AddRadial,
        Self::AddBrush,
        Self::BrushErase,
        Self::BrushSize,
        Self::BrushSoftness,
        Self::BrushFlow,
        Self::BrushFull,
        Self::MaskOn,
        Self::MaskDelete,
        Self::MaskInvert,
        Self::MaskFeather,
        Self::MaskShowOverlay,
        Self::MaskDone,
        Self::MasksFull,
        Self::MaskNoRecycle,
        Self::SpotNoRecycle,
        Self::RemoveNoRecycle,
        Self::MaskNoRating,
        Self::PickNeutral,
        Self::PickNeutralHint,
        Self::NeutralTooDark,
        Self::NeutralClipped,
        Self::NeutralUnreadable,
        Self::LocalEdit,
        Self::PanelRetouch,
        Self::SpotTool,
        Self::SpotToolTip,
        Self::SpotHint,
        Self::SpotHeal,
        Self::SpotClone,
        Self::SpotOpacity,
        Self::SpotSize,
        Self::SpotShowRings,
        Self::SpotsFull,
        Self::SpotNoSource,
        Self::SpotRemoval,
        Self::BlemishFind,
        Self::BlemishFindHint,
        Self::BlemishCancel,
        Self::BlemishDiscard,
        Self::BlemishChooseNone,
        Self::BlemishChooseAll,
        Self::BlemishSensitivity,
        Self::BlemishCheckRings,
        Self::BlemishMoles,
        Self::BlemishNone,
        Self::BlemishNotFull,
        Self::BlemishFailed,
        Self::SoftSkin,
        Self::SoftSkinTip,
        Self::WhitenTeeth,
        Self::BrightenEyes,
        Self::RedEye,
        Self::PortraitHint,
        Self::AutoTone,
        Self::AutoBalance,
        Self::AutoSelected,
        Self::AutoNoGrey,
        Self::AutoUnreadable,
    ];
}

fn english(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Nothing left to undo".to_owned(),
        WorkspaceText::NothingToRedo => "Nothing left to redo".to_owned(),
        WorkspaceText::PanelHistory => "History".to_owned(),
        WorkspaceText::HistoryStart => "Start".to_owned(),
        WorkspaceText::HistorySeveral => "Several settings".to_owned(),
        WorkspaceText::ModuleLibrary => "Library".to_owned(),
        WorkspaceText::ModuleDevelop => "Develop".to_owned(),
        WorkspaceText::ViewLoupe => "Loupe".to_owned(),
        WorkspaceText::ViewCompare => "Compare".to_owned(),
        WorkspaceText::ViewSurvey => "Survey".to_owned(),
        WorkspaceText::ViewGrid => "Grid".to_owned(),
        WorkspaceText::SwitchToWorkspace => "Switch to workspace layout".to_owned(),
        WorkspaceText::SwitchToClassic => "Switch to classic layout".to_owned(),
        WorkspaceText::PanelDetails => "Photo details".to_owned(),
        WorkspaceText::PanelDevelop => "Develop settings".to_owned(),
        WorkspaceText::PanelCurve => "Tone curve".to_owned(),
        WorkspaceText::PanelGeometry => "Geometry".to_owned(),
        WorkspaceText::RotateLeft => "Rotate left".to_owned(),
        WorkspaceText::RotateRight => "Rotate right".to_owned(),
        WorkspaceText::Rotate180 => "Rotate 180°".to_owned(),
        WorkspaceText::PanelNavigator => "Navigator".to_owned(),
        WorkspaceText::PanelHistogram => "Histogram".to_owned(),
        WorkspaceText::HistogramNote => "Of the displayed preview".to_owned(),
        WorkspaceText::PanelFolders => "Folders".to_owned(),
        WorkspaceText::ListingFolders => "Listing folders…".to_owned(),
        WorkspaceText::PanelCollections => "Collections".to_owned(),
        WorkspaceText::NewCollection => "New collection".to_owned(),
        WorkspaceText::RenameCollection => "Rename".to_owned(),
        WorkspaceText::DeleteCollection => "Delete".to_owned(),
        WorkspaceText::QuickCollection => "Quick Collection".to_owned(),
        WorkspaceText::PanelPresets => "Presets".to_owned(),
        WorkspaceText::SavePreset => "Save preset".to_owned(),
        WorkspaceText::CopyEdits => "Copy edits".to_owned(),
        WorkspaceText::PasteEdits => "Paste edits".to_owned(),
        WorkspaceText::PanelRating => "Rating".to_owned(),
        WorkspaceText::TurnOnRatings => "Turn on ratings".to_owned(),
        WorkspaceText::PanelFilters => "Filters".to_owned(),
        WorkspaceText::FilterStars => "Stars".to_owned(),
        WorkspaceText::FilterFlag => "Flag".to_owned(),
        WorkspaceText::FilterLabel => "Label".to_owned(),
        WorkspaceText::FilterCamera => "Camera".to_owned(),
        WorkspaceText::FilterLens => "Lens".to_owned(),
        WorkspaceText::FilterIso => "ISO".to_owned(),
        WorkspaceText::ClearFilters => "Clear filters".to_owned(),
        WorkspaceText::ReadPhotoDetails => "Read photo details".to_owned(),
        WorkspaceText::NoMatch => "No photo matches".to_owned(),
        WorkspaceText::SortBy => "Sort by".to_owned(),
        WorkspaceText::SortAscending => "Ascending".to_owned(),
        WorkspaceText::SortDescending => "Descending".to_owned(),
        WorkspaceText::Export => "Export".to_owned(),
        WorkspaceText::ResetAll => "Reset all".to_owned(),
        WorkspaceText::BeforeAfter => "Before / After".to_owned(),
        WorkspaceText::ZoomFit => "Fit".to_owned(),
        WorkspaceText::ZoomActual => "100%".to_owned(),
        WorkspaceText::ZoomIn => "Zoom in".to_owned(),
        WorkspaceText::ZoomOut => "Zoom out".to_owned(),
        WorkspaceText::ThumbnailSize => "Thumbnail size".to_owned(),
        WorkspaceText::BeforeShown => "Before: the unedited photo".to_owned(),
        WorkspaceText::Crop => "Crop".to_owned(),
        WorkspaceText::KeepRatio => "Keep ratio".to_owned(),
        WorkspaceText::NotWithSelection => "Not available while several photos are selected".to_owned(),
        WorkspaceText::PanelColourMix => "Colour mix".to_owned(),
        WorkspaceText::MixHue => "Hue".to_owned(),
        WorkspaceText::MixSaturation => "Saturation".to_owned(),
        WorkspaceText::MixLuminance => "Luminance".to_owned(),
        WorkspaceText::PanelSharpness => "Sharpness and noise".to_owned(),
        WorkspaceText::JudgeAtActualSize => "Best judged at 100%".to_owned(),
        WorkspaceText::PanelEffects => "Effects".to_owned(),
        WorkspaceText::PanelLens => "Lens corrections".to_owned(),
        WorkspaceText::PanelVersions => "Versions".to_owned(),
        WorkspaceText::SaveVersion => "Save as version".to_owned(),
        WorkspaceText::ReplaceVersion => "Replace with current edit".to_owned(),
        WorkspaceText::RenameVersion => "Rename version".to_owned(),
        WorkspaceText::DeleteVersion => "Delete version".to_owned(),
        WorkspaceText::VersionName => "Name:".to_owned(),
        WorkspaceText::VersionUnreadable => "Made by a newer version of the app; it cannot be applied".to_owned(),
        WorkspaceText::VersionsNotRead => "Versions could not be read".to_owned(),
        WorkspaceText::TooManyVersions => "This photo already has as many versions as it can have".to_owned(),
        WorkspaceText::NoRoomForVersions => "There is no room for another version".to_owned(),
        WorkspaceText::VersionGone => "This version is not there any more".to_owned(),
        WorkspaceText::VersionMasksUnreadable => {
            "The masks and spots of this version could not be read; it was not applied".to_owned()
        }
        WorkspaceText::ExportVersion => "Export version".to_owned(),
        WorkspaceText::ExportAllVersions => "Export all versions".to_owned(),
        WorkspaceText::OpenAll => "Open all (every folder)".to_owned(),
        WorkspaceText::RunAgain => "Run again".to_owned(),
        WorkspaceText::BackToFolder => "Back to folder".to_owned(),
        WorkspaceText::NotInList => "Not available for a list from several folders: open a folder first".to_owned(),
        WorkspaceText::UndoLeavesList => "Undo: the photo is not in this list, opening its folder".to_owned(),
        WorkspaceText::PanelMasks => "Masks".to_owned(),
        WorkspaceText::AddLinear => "Add gradient".to_owned(),
        WorkspaceText::AddRadial => "Add radial".to_owned(),
        WorkspaceText::AddBrush => "Add brush".to_owned(),
        WorkspaceText::BrushErase => "Erase (E)".to_owned(),
        WorkspaceText::BrushSize => "Size ([ ], wheel)".to_owned(),
        WorkspaceText::BrushSoftness => "Softness".to_owned(),
        WorkspaceText::BrushFlow => "Flow".to_owned(),
        WorkspaceText::BrushFull => "The brush is full: a photo holds up to 8000 points and 1000 strokes".to_owned(),
        WorkspaceText::MaskOn => "On".to_owned(),
        WorkspaceText::MaskDelete => "Delete".to_owned(),
        WorkspaceText::MaskInvert => "Invert".to_owned(),
        WorkspaceText::MaskFeather => "Feather".to_owned(),
        WorkspaceText::MaskShowOverlay => "Show mask (O)".to_owned(),
        WorkspaceText::MaskDone => "Done".to_owned(),
        WorkspaceText::MasksFull => "A photo can hold up to 8 masks".to_owned(),
        WorkspaceText::MaskNoRecycle => "Close the mask tool (Esc) before deleting a photo".to_owned(),
        WorkspaceText::SpotNoRecycle => "Close the Spot tool (Esc) before deleting a photo".to_owned(),
        WorkspaceText::RemoveNoRecycle => "Close the Remove tool (Esc) before deleting a photo".to_owned(),
        WorkspaceText::MaskNoRating => "Close the tool (Esc) before rating a photo".to_owned(),
        WorkspaceText::PickNeutral => "Pick neutral point".to_owned(),
        WorkspaceText::PickNeutralHint => "Click something that should be grey (Esc to cancel)".to_owned(),
        WorkspaceText::NeutralTooDark => "This spot is too dark: click a lighter grey".to_owned(),
        WorkspaceText::NeutralClipped => "This spot is clipped: click a darker grey".to_owned(),
        WorkspaceText::NeutralUnreadable => "This spot could not be read".to_owned(),
        WorkspaceText::LocalEdit => "Local edit".to_owned(),
        WorkspaceText::PanelRetouch => "Retouch".to_owned(),
        WorkspaceText::SpotTool => "Spot".to_owned(),
        WorkspaceText::SpotToolTip => format!(
            "Removes dust and small blemishes with up to {MAX_SPOTS} round spots on fairly even surroundings; it does \
             not remove objects. [ and ] size, Backspace deletes."
        ),
        WorkspaceText::SpotHint => "Click a blemish; Backspace deletes".to_owned(),
        WorkspaceText::SpotHeal => "Heal".to_owned(),
        WorkspaceText::SpotClone => "Clone".to_owned(),
        WorkspaceText::SpotOpacity => "Opacity".to_owned(),
        WorkspaceText::SpotSize => "Size ([ ], wheel)".to_owned(),
        WorkspaceText::SpotShowRings => "Show spots (O)".to_owned(),
        WorkspaceText::SpotsFull => format!("A photo can hold up to {MAX_SPOTS} spots"),
        WorkspaceText::SpotNoSource => "No source to copy from was found for this spot".to_owned(),
        WorkspaceText::SpotRemoval => "Spot removal".to_owned(),
        WorkspaceText::BlemishFind => "Find blemishes".to_owned(),
        WorkspaceText::BlemishFindHint => {
            "Looks at the part of the photo on screen: zoom in on the face first".to_owned()
        }
        WorkspaceText::BlemishCancel => "Cancel".to_owned(),
        WorkspaceText::BlemishDiscard => "Discard".to_owned(),
        WorkspaceText::BlemishChooseNone => "Choose none".to_owned(),
        WorkspaceText::BlemishChooseAll => "Choose all".to_owned(),
        WorkspaceText::BlemishSensitivity => "Sensitivity".to_owned(),
        WorkspaceText::BlemishCheckRings => "Check the rings: click one to leave it out".to_owned(),
        WorkspaceText::BlemishMoles => "Possible moles are not chosen".to_owned(),
        WorkspaceText::BlemishNone => "No blemishes found in the part on screen".to_owned(),
        WorkspaceText::BlemishNotFull => "The full picture is not ready yet; try again in a moment".to_owned(),
        WorkspaceText::BlemishFailed => "This photo could not be searched".to_owned(),
        WorkspaceText::SoftSkin => "Soften skin".to_owned(),
        WorkspaceText::SoftSkinTip => {
            "Paint over skin to soften it. It works on brightness detail only and does not even out red patches."
                .to_owned()
        }
        WorkspaceText::WhitenTeeth => "Whiten teeth".to_owned(),
        WorkspaceText::BrightenEyes => "Brighten eyes".to_owned(),
        WorkspaceText::RedEye => "Red eye".to_owned(),
        WorkspaceText::PortraitHint => "Its values are under Masks".to_owned(),
        WorkspaceText::AutoTone => "Auto".to_owned(),
        WorkspaceText::AutoBalance => "Auto white balance".to_owned(),
        WorkspaceText::AutoSelected => "Auto for the selected photos".to_owned(),
        WorkspaceText::AutoNoGrey => "No trustworthy grey in this photo: the white balance was not changed".to_owned(),
        WorkspaceText::AutoUnreadable => "Auto could not read this photo".to_owned(),
    }
}

fn vietnamese(text: WorkspaceText) -> String {
    match text {
        WorkspaceText::NothingToUndo => "Không còn gì để hoàn tác".to_owned(),
        WorkspaceText::NothingToRedo => "Không còn gì để làm lại".to_owned(),
        WorkspaceText::PanelHistory => "Lịch sử".to_owned(),
        WorkspaceText::HistoryStart => "Ban đầu".to_owned(),
        WorkspaceText::HistorySeveral => "Nhiều thông số".to_owned(),
        WorkspaceText::ModuleLibrary => "Thư viện".to_owned(),
        WorkspaceText::ModuleDevelop => "Chỉnh sửa".to_owned(),
        WorkspaceText::ViewLoupe => "Một ảnh".to_owned(),
        WorkspaceText::ViewCompare => "So sánh".to_owned(),
        WorkspaceText::ViewSurvey => "Khảo sát".to_owned(),
        WorkspaceText::ViewGrid => "Lưới".to_owned(),
        WorkspaceText::SwitchToWorkspace => "Chuyển sang bố cục không gian làm việc".to_owned(),
        WorkspaceText::SwitchToClassic => "Chuyển sang bố cục cổ điển".to_owned(),
        WorkspaceText::PanelDetails => "Thông tin ảnh".to_owned(),
        WorkspaceText::PanelDevelop => "Thông số chỉnh sửa".to_owned(),
        WorkspaceText::PanelCurve => "Đường cong tông màu".to_owned(),
        WorkspaceText::PanelGeometry => "Hình học".to_owned(),
        WorkspaceText::RotateLeft => "Xoay trái".to_owned(),
        WorkspaceText::RotateRight => "Xoay phải".to_owned(),
        WorkspaceText::Rotate180 => "Xoay 180°".to_owned(),
        WorkspaceText::PanelNavigator => "Điều hướng".to_owned(),
        WorkspaceText::PanelHistogram => "Biểu đồ màu".to_owned(),
        WorkspaceText::HistogramNote => "Theo ảnh xem trước đang hiển thị".to_owned(),
        WorkspaceText::PanelFolders => "Thư mục".to_owned(),
        WorkspaceText::ListingFolders => "Đang liệt kê thư mục…".to_owned(),
        WorkspaceText::PanelCollections => "Bộ sưu tập".to_owned(),
        WorkspaceText::NewCollection => "Bộ sưu tập mới".to_owned(),
        WorkspaceText::RenameCollection => "Đổi tên".to_owned(),
        WorkspaceText::DeleteCollection => "Xoá".to_owned(),
        WorkspaceText::QuickCollection => "Bộ sưu tập nhanh".to_owned(),
        WorkspaceText::PanelPresets => "Thiết lập sẵn".to_owned(),
        WorkspaceText::SavePreset => "Lưu thiết lập sẵn".to_owned(),
        WorkspaceText::CopyEdits => "Sao chép chỉnh sửa".to_owned(),
        WorkspaceText::PasteEdits => "Dán chỉnh sửa".to_owned(),
        WorkspaceText::PanelRating => "Xếp hạng".to_owned(),
        WorkspaceText::TurnOnRatings => "Bật xếp hạng".to_owned(),
        WorkspaceText::PanelFilters => "Bộ lọc".to_owned(),
        WorkspaceText::FilterStars => "Số sao".to_owned(),
        WorkspaceText::FilterFlag => "Cờ".to_owned(),
        WorkspaceText::FilterLabel => "Nhãn màu".to_owned(),
        WorkspaceText::FilterCamera => "Máy ảnh".to_owned(),
        WorkspaceText::FilterLens => "Ống kính".to_owned(),
        WorkspaceText::FilterIso => "ISO".to_owned(),
        WorkspaceText::ClearFilters => "Bỏ bộ lọc".to_owned(),
        WorkspaceText::ReadPhotoDetails => "Đọc thông tin ảnh".to_owned(),
        WorkspaceText::NoMatch => "Không có ảnh nào khớp".to_owned(),
        WorkspaceText::SortBy => "Sắp xếp theo".to_owned(),
        WorkspaceText::SortAscending => "Tăng dần".to_owned(),
        WorkspaceText::SortDescending => "Giảm dần".to_owned(),
        WorkspaceText::Export => "Xuất ảnh".to_owned(),
        WorkspaceText::ResetAll => "Đặt lại tất cả".to_owned(),
        WorkspaceText::BeforeAfter => "Trước / Sau".to_owned(),
        WorkspaceText::ZoomFit => "Vừa khung".to_owned(),
        WorkspaceText::ZoomActual => "100%".to_owned(),
        WorkspaceText::ZoomIn => "Phóng to".to_owned(),
        WorkspaceText::ZoomOut => "Thu nhỏ".to_owned(),
        WorkspaceText::ThumbnailSize => "Cỡ ảnh thu nhỏ".to_owned(),
        WorkspaceText::BeforeShown => "Trước khi sửa: ảnh gốc".to_owned(),
        WorkspaceText::Crop => "Cắt ảnh".to_owned(),
        WorkspaceText::KeepRatio => "Giữ tỉ lệ".to_owned(),
        WorkspaceText::NotWithSelection => "Không dùng được khi đang chọn nhiều ảnh".to_owned(),
        WorkspaceText::PanelColourMix => "Trộn màu".to_owned(),
        WorkspaceText::MixHue => "Tông màu".to_owned(),
        WorkspaceText::MixSaturation => "Bão hoà".to_owned(),
        WorkspaceText::MixLuminance => "Độ sáng".to_owned(),
        WorkspaceText::PanelSharpness => "Độ nét và nhiễu".to_owned(),
        WorkspaceText::JudgeAtActualSize => "Nên xem ở mức 100%".to_owned(),
        WorkspaceText::PanelEffects => "Hiệu ứng".to_owned(),
        WorkspaceText::PanelLens => "Hiệu chỉnh ống kính".to_owned(),
        WorkspaceText::PanelVersions => "Phiên bản".to_owned(),
        WorkspaceText::SaveVersion => "Lưu thành phiên bản".to_owned(),
        WorkspaceText::ReplaceVersion => "Thay bằng chỉnh sửa hiện tại".to_owned(),
        WorkspaceText::RenameVersion => "Đổi tên phiên bản".to_owned(),
        WorkspaceText::DeleteVersion => "Xoá phiên bản".to_owned(),
        WorkspaceText::VersionName => "Tên:".to_owned(),
        WorkspaceText::VersionUnreadable => "Do ứng dụng đời mới hơn tạo; không áp dụng được".to_owned(),
        WorkspaceText::VersionsNotRead => "Không đọc được các phiên bản".to_owned(),
        WorkspaceText::TooManyVersions => "Ảnh này đã có số phiên bản tối đa".to_owned(),
        WorkspaceText::NoRoomForVersions => "Không còn chỗ cho phiên bản khác".to_owned(),
        WorkspaceText::VersionGone => "Phiên bản này không còn nữa".to_owned(),
        WorkspaceText::VersionMasksUnreadable => {
            "Không đọc được vùng chỉnh và điểm sửa của phiên bản này; chưa áp dụng".to_owned()
        }
        WorkspaceText::ExportVersion => "Xuất phiên bản".to_owned(),
        WorkspaceText::ExportAllVersions => "Xuất mọi phiên bản".to_owned(),
        WorkspaceText::OpenAll => "Mở tất cả (mọi thư mục)".to_owned(),
        WorkspaceText::RunAgain => "Chạy lại".to_owned(),
        WorkspaceText::BackToFolder => "Trở về thư mục".to_owned(),
        WorkspaceText::NotInList => "Không dùng được với danh sách từ nhiều thư mục: hãy mở một thư mục".to_owned(),
        WorkspaceText::UndoLeavesList => "Hoàn tác: ảnh không thuộc danh sách này, đang mở thư mục của ảnh".to_owned(),
        WorkspaceText::PanelMasks => "Vùng chỉnh".to_owned(),
        WorkspaceText::AddLinear => "Thêm dải chuyển".to_owned(),
        WorkspaceText::AddRadial => "Thêm vùng tròn".to_owned(),
        WorkspaceText::AddBrush => "Thêm vùng cọ".to_owned(),
        WorkspaceText::BrushErase => "Tẩy (E)".to_owned(),
        WorkspaceText::BrushSize => "Cỡ cọ ([ ], cuộn chuột)".to_owned(),
        WorkspaceText::BrushSoftness => "Độ mềm".to_owned(),
        WorkspaceText::BrushFlow => "Độ đậm".to_owned(),
        WorkspaceText::BrushFull => "Cọ đã đầy: mỗi ảnh chỉ có tối đa 8000 điểm và 1000 nét".to_owned(),
        WorkspaceText::MaskOn => "Bật".to_owned(),
        WorkspaceText::MaskDelete => "Xoá".to_owned(),
        WorkspaceText::MaskInvert => "Đảo vùng".to_owned(),
        WorkspaceText::MaskFeather => "Làm mềm viền".to_owned(),
        WorkspaceText::MaskShowOverlay => "Hiện vùng chỉnh (O)".to_owned(),
        WorkspaceText::MaskDone => "Xong".to_owned(),
        WorkspaceText::MasksFull => "Mỗi ảnh chỉ có tối đa 8 vùng chỉnh".to_owned(),
        WorkspaceText::MaskNoRecycle => "Đóng công cụ vùng chỉnh (Esc) rồi mới xoá ảnh".to_owned(),
        WorkspaceText::SpotNoRecycle => "Đóng công cụ Xoá mụn (Esc) rồi mới xoá ảnh".to_owned(),
        WorkspaceText::RemoveNoRecycle => "Đóng công cụ Xoá vật (Esc) rồi mới xoá ảnh".to_owned(),
        WorkspaceText::MaskNoRating => "Đóng công cụ (Esc) rồi mới đánh giá ảnh".to_owned(),
        WorkspaceText::PickNeutral => "Chọn điểm xám".to_owned(),
        WorkspaceText::PickNeutralHint => "Bấm vào chỗ đáng lẽ phải xám (Esc để huỷ)".to_owned(),
        WorkspaceText::NeutralTooDark => "Chỗ này quá tối: hãy bấm vào vùng xám sáng hơn".to_owned(),
        WorkspaceText::NeutralClipped => "Chỗ này bị cháy sáng: hãy bấm vào vùng xám tối hơn".to_owned(),
        WorkspaceText::NeutralUnreadable => "Không đọc được chỗ này".to_owned(),
        WorkspaceText::LocalEdit => "Chỉnh cục bộ".to_owned(),
        WorkspaceText::PanelRetouch => "Chỉnh da và vết".to_owned(),
        WorkspaceText::SpotTool => "Xoá mụn".to_owned(),
        WorkspaceText::SpotToolTip => format!(
            "Xoá bụi và vết nhỏ bằng tối đa {MAX_SPOTS} vòng tròn trên nền khá đều màu; không dùng để xoá vật thể. \
             [ và ] đổi cỡ, Backspace xoá."
        ),
        WorkspaceText::SpotHint => "Bấm vào vết; Backspace để xoá".to_owned(),
        WorkspaceText::SpotHeal => "Hoà màu".to_owned(),
        WorkspaceText::SpotClone => "Sao chép".to_owned(),
        WorkspaceText::SpotOpacity => "Độ đậm".to_owned(),
        WorkspaceText::SpotSize => "Cỡ vết ([ ], cuộn chuột)".to_owned(),
        WorkspaceText::SpotShowRings => "Hiện vòng tròn (O)".to_owned(),
        WorkspaceText::SpotsFull => format!("Mỗi ảnh chỉ có tối đa {MAX_SPOTS} vết"),
        WorkspaceText::SpotNoSource => "Không tìm được vùng nguồn cho vết này".to_owned(),
        WorkspaceText::SpotRemoval => "Xoá mụn".to_owned(),
        WorkspaceText::BlemishFind => "Tìm mụn".to_owned(),
        WorkspaceText::BlemishFindHint => "Chỉ tìm trong phần ảnh đang thấy: hãy phóng to khuôn mặt trước".to_owned(),
        WorkspaceText::BlemishCancel => "Huỷ".to_owned(),
        WorkspaceText::BlemishDiscard => "Bỏ hết".to_owned(),
        WorkspaceText::BlemishChooseNone => "Bỏ chọn hết".to_owned(),
        WorkspaceText::BlemishChooseAll => "Chọn hết".to_owned(),
        WorkspaceText::BlemishSensitivity => "Độ nhạy".to_owned(),
        WorkspaceText::BlemishCheckRings => "Xem lại các vòng: bấm vào vòng để bỏ ra".to_owned(),
        WorkspaceText::BlemishMoles => "Nốt có thể là nốt ruồi không được chọn".to_owned(),
        WorkspaceText::BlemishNone => "Không tìm thấy nốt nào trong phần ảnh đang thấy".to_owned(),
        WorkspaceText::BlemishNotFull => "Ảnh đầy đủ chưa sẵn sàng; hãy thử lại sau giây lát".to_owned(),
        WorkspaceText::BlemishFailed => "Không tìm được trên ảnh này".to_owned(),
        WorkspaceText::SoftSkin => "Làm mịn da".to_owned(),
        WorkspaceText::SoftSkinTip => {
            "Tô lên da để làm mịn. Chỉ tác động lên chi tiết sáng tối, không làm đều các mảng đỏ.".to_owned()
        }
        WorkspaceText::WhitenTeeth => "Làm trắng răng".to_owned(),
        WorkspaceText::BrightenEyes => "Làm sáng mắt".to_owned(),
        WorkspaceText::RedEye => "Khử mắt đỏ".to_owned(),
        WorkspaceText::PortraitHint => "Thông số nằm ở mục Vùng chỉnh".to_owned(),
        WorkspaceText::AutoTone => "Tự động".to_owned(),
        WorkspaceText::AutoBalance => "Cân bằng trắng tự động".to_owned(),
        WorkspaceText::AutoSelected => "Tự động cho các ảnh đã chọn".to_owned(),
        WorkspaceText::AutoNoGrey => "Ảnh không có vùng xám đáng tin: giữ nguyên cân bằng trắng".to_owned(),
        WorkspaceText::AutoUnreadable => "Tự động không đọc được ảnh này".to_owned(),
    }
}

fn is_vietnamese(language_code: &str) -> bool {
    let primary = language_code.trim().split(['-', '_']).next().unwrap_or("");
    primary.eq_ignore_ascii_case("vi")
}

/// The text for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: WorkspaceText) -> String {
    if is_vietnamese(language_code) {
        vietnamese(text)
    } else {
        english(text)
    }
}

/// How many photos are selected; `count` is two or more, so English needs no singular.
pub fn selected_count(language_code: &str, count: usize) -> String {
    if is_vietnamese(language_code) {
        format!("Đã chọn {count} ảnh")
    } else {
        format!("{count} photos selected")
    }
}

/// The name of a brush mask in its list; `number` counts from 1.
pub fn brush_name(language_code: &str, number: usize) -> String {
    let kind = if is_vietnamese(language_code) { "Cọ" } else { "Brush" };
    format!("{kind} {number}")
}

/// The name of a gradient or a radial mask in its list; `number` counts from 1.
pub fn mask_name(language_code: &str, radial: bool, number: usize) -> String {
    let kind = match (is_vietnamese(language_code), radial) {
        (true, true) => "Vùng tròn",
        (true, false) => "Dải chuyển",
        (false, true) => "Radial",
        (false, false) => "Gradient",
    };
    format!("{kind} {number}")
}

/// The number of spots of a photo, under its limit.
pub fn spot_count(language_code: &str, count: usize) -> String {
    let name = if is_vietnamese(language_code) {
        "Số vết"
    } else {
        "Spots"
    };
    format!("{name}: {count} / {MAX_SPOTS}")
}

/// The button that heals the `count` chosen blemishes.
pub fn blemish_heal(language_code: &str, count: usize) -> String {
    if is_vietnamese(language_code) {
        format!("Xoá {count} nốt")
    } else {
        format!("Heal {count}")
    }
}

/// What a heal left out: the places without a source and those beyond the limit of the photo.
pub fn blemish_left_out(language_code: &str, no_source: usize, over: usize) -> String {
    let vietnamese = is_vietnamese(language_code);
    let mut parts = Vec::new();
    if no_source > 0 {
        parts.push(if vietnamese {
            format!("Bỏ qua {no_source} nốt: không có vùng để sao chép")
        } else {
            format!("{no_source} left out: no source to copy from")
        });
    }
    if over > 0 {
        parts.push(if vietnamese {
            format!("{over} nốt không vừa: mỗi ảnh chỉ có tối đa {MAX_SPOTS} vết")
        } else {
            format!("{over} did not fit: a photo holds up to {MAX_SPOTS} spots")
        });
    }
    parts.join(". ")
}

/// The name a new version gets.
pub fn version_name(language_code: &str, number: u64) -> String {
    if is_vietnamese(language_code) {
        format!("Phiên bản {number}")
    } else {
        format!("Version {number}")
    }
}

/// The name under which the current edit is kept before `name` is applied.
pub fn before_applying(language_code: &str, name: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Trước khi áp dụng {name}")
    } else {
        format!("Before applying {name}")
    }
}

/// The hover text of a version.
pub fn apply_version(language_code: &str, name: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Áp dụng {name}")
    } else {
        format!("Apply {name}")
    }
}

/// The button that brings a deleted version back.
pub fn undo_delete_version(language_code: &str, name: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Khôi phục {name}")
    } else {
        format!("Undo delete: {name}")
    }
}

/// A change of the versions was not written.
pub fn version_not_saved(language_code: &str, detail: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Không lưu được phiên bản: {detail}.")
    } else {
        format!("The version was not saved: {detail}.")
    }
}

/// Why an edit or a version that newly names a denoised picture that is gone was not stored.
pub fn noise_picture_gone(language_code: &str) -> String {
    if is_vietnamese(language_code) {
        "ảnh khử nhiễu của chỉnh sửa này không còn, hãy chạy khử nhiễu lại".to_owned()
    } else {
        "the noise reduction picture of this edit is gone, run noise reduction again".to_owned()
    }
}

/// Asked when the current edit could not be kept before a version replaces it.
pub fn apply_without_keeping(language_code: &str, detail: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Không giữ được chỉnh sửa hiện tại thành phiên bản: {detail}. Vẫn áp dụng phiên bản đã chọn?")
    } else {
        format!("The current edit could not be kept as a version: {detail}. Apply the version anyway?")
    }
}

/// Title of the question about lost masks.
pub fn drop_locals_title(language_code: &str) -> String {
    if is_vietnamese(language_code) {
        "Bỏ chỉnh sửa cục bộ của ảnh này".to_owned()
    } else {
        "Drop the local edits of this photo".to_owned()
    }
}

/// Asked when the masks of a photo are missing or damaged.
pub fn drop_locals_question(language_code: &str, file: &str) -> String {
    if is_vietnamese(language_code) {
        format!(
            "Chỉnh sửa cục bộ của “{file}” bị thiếu hoặc hỏng nên không thể chỉnh sửa hay xuất ảnh này. Bỏ chỉnh sửa \
             cục bộ của ảnh? Các chỉnh sửa khác được giữ nguyên."
        )
    } else {
        format!(
            "The local edits of “{file}” are missing or damaged, so the photo cannot be edited or exported. Drop its \
             local edits? Its other edits stay."
        )
    }
}

/// Asked before the current edit is written over a version.
pub fn replace_version_question(language_code: &str, name: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Thay “{name}” bằng chỉnh sửa hiện tại?")
    } else {
        format!("Replace “{name}” with the current edit?")
    }
}

/// The versions of a moved, copied or renamed file were not taken along.
pub fn versions_not_followed(language_code: &str, detail: &str) -> String {
    if is_vietnamese(language_code) {
        format!("Phiên bản chỉnh sửa không đi theo tệp: {detail}.")
    } else {
        format!("The versions did not follow the file: {detail}.")
    }
}

/// Asked before the duplicate cleanup removes photos that have stored versions.
pub fn removes_versions(language_code: &str, count: usize) -> String {
    if is_vietnamese(language_code) {
        format!("Có {count} ảnh sắp xoá đang có phiên bản chỉnh sửa. Tiếp tục?")
    } else if count == 1 {
        "1 photo to be removed has stored versions of its edits. Continue?".to_owned()
    } else {
        format!("{count} photos to be removed have stored versions of their edits. Continue?")
    }
}

/// The status of a loaded list: the photos shown, then what is not among them.
pub fn list_loaded(language_code: &str, shown: i32, report: &ListReport) -> String {
    let first = if is_vietnamese(language_code) {
        format!("Đang hiện {shown} ảnh")
    } else {
        format!("Photos shown: {shown}")
    };
    with_left_out(language_code, first, report)
}

/// A list of which nothing can be shown.
pub fn list_empty(language_code: &str, name: &str, report: &ListReport) -> String {
    let first = if is_vietnamese(language_code) {
        format!("Không có ảnh nào để hiện trong \"{name}\"")
    } else {
        format!("No photo of \"{name}\" can be shown")
    };
    with_left_out(language_code, first, report)
}

/// A collection above the limit of a list.
pub fn list_too_long(language_code: &str, name: &str, count: usize, limit: usize) -> String {
    if is_vietnamese(language_code) {
        format!("\"{name}\" có {count} ảnh, quá giới hạn {limit} ảnh của một danh sách")
    } else {
        format!("\"{name}\" holds {count} photos, more than the {limit} a list can show")
    }
}

fn with_left_out(language_code: &str, mut text: String, report: &ListReport) -> String {
    let vi = is_vietnamese(language_code);
    let parts = [
        (
            report.missing_files,
            if vi {
                "Không còn tồn tại"
            } else {
                "No longer present"
            },
        ),
        (
            report.unreachable_files,
            if vi {
                "Trên ổ đĩa hoặc thư mục không đọc được"
            } else {
                "On a drive that is not connected or a folder that cannot be read"
            },
        ),
        (
            report.unsupported_files,
            if vi {
                "Loại tệp đang tắt trong cài đặt"
            } else {
                "Of a type the settings do not show"
            },
        ),
    ];
    for (count, label) in parts {
        if count > 0 {
            text.push_str(&format!(". {label}: {count}"));
        }
    }
    text
}
