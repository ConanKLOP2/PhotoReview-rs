//! The shared Rust-only en/vi text table of the Lightroom-style features (`docs/LIGHTROOM-PLAN.md`): the language
//! catalogs (`assets/languages/*.json`) are synced from C# and have no keys for them. English and Vietnamese by the
//! current UI language code, English for every other language (like `theme::texts`). A sidecar is called the same as in
//! `pr_core::file_actions::companion_texts` ("sidecar" / "tệp đi kèm").

use crate::coordinators::raw_sensor::NOISE_BASE_LOST;
use crate::viewmodels::edit::{CROP_RATIOS, EditParam, MixAxis, MixBand, RawField};
use pr_core::edit::recipe::LENS_MIDPOINT_LIMIT;
use pr_imaging::develop::ProfileRefusal;

use crate::coordinators::lens_lookup::LensRefusal;

/// Which value a key changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueText {
    Rating,
    Flag,
    Label,
    Keywords,
    /// The text properties of a photo.
    Info,
}

/// Where a change goes: the XMP sidecar or the XMP inside the JPEG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Sidecar,
    Jpeg,
}

/// Which sentence. A `&str` named `detail` is the message of the system or of the XMP parser, in its own language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeatureText<'a> {
    /// A change was not saved; `reason` is one of the sentences below.
    NotSaved {
        value: ValueText,
        file: &'a str,
        reason: &'a str,
    },
    /// The status line of an undone change.
    Undone {
        value: ValueText,
        file: &'a str,
    },
    /// A change was not undone; `reason` is one of the sentences below.
    NotUndone {
        value: ValueText,
        file: &'a str,
        reason: &'a str,
    },
    /// Reason: the value in the sidecar is no longer the one the app wrote.
    ChangedSince,
    /// Reason: the old value is one the app cannot write.
    OldValueUnknown,
    /// Reason: a JPEG without a same-name RAW.
    LoneJpeg,
    /// Reason: writing into JPEG files is switched off.
    JpegSwitchedOff,
    /// Reason: the JPEG was not changed.
    JpegKept {
        detail: &'a str,
    },
    /// Reason: the JPEG is marked read-only.
    JpegReadOnly,
    /// Reason: another program kept changing the JPEG.
    JpegBusy,
    /// Reason: no backup of the JPEG's metadata, so nothing was changed.
    JpegNoBackup {
        detail: &'a str,
    },
    /// Reason: a failed swap left a whole copy of the photo in `kept`.
    JpegStranded {
        kept: &'a str,
        detail: &'a str,
    },
    /// Of two places only `saved` was written; `reason` is one of the sentences above.
    PartlySaved {
        value: ValueText,
        file: &'a str,
        saved: Place,
        reason: &'a str,
    },
    /// Of two places only `saved` was undone.
    PartlyUndone {
        value: ValueText,
        file: &'a str,
        saved: Place,
        reason: &'a str,
    },
    /// Reason: DNG, TIFF, PNG, HEIC and every other format.
    ReadOnlyFormat,
    /// Reason: the settings file of the feature cannot be trusted.
    SettingsNotUnderstood,
    /// Reason: the settings file says rating is off.
    SwitchedOff,
    /// Reason: `<base>.xmp` belongs to the image `<base>`.
    SidecarOfAnotherImage,
    /// Reason: the sidecar is marked read-only.
    ReadOnlySidecar,
    /// Reason: the photo is gone.
    PhotoMissing,
    /// Reason: two sidecars differ only in letter case.
    AmbiguousSidecar,
    /// Reason: another program kept changing the sidecar.
    SidecarBusy,
    /// Reason: the sidecar is refused by the parser and left as it is.
    BadSidecar {
        detail: &'a str,
    },
    /// Reason: no backup, so nothing was changed.
    NoBackup {
        detail: &'a str,
    },
    /// Reason: any other failure.
    Failed {
        detail: &'a str,
    },
    /// Reason: a failed swap left the content in another file, named by `kept`.
    Stranded {
        kept: &'a str,
        detail: &'a str,
    },
    /// A file action or held keys were dropped, because the photo they were meant for is no longer certain.
    ActionNotRun,
    /// Shift on a rating, flag or label key did not move on: a file command waits for this photo.
    AdvanceHeld,
    /// Title of the dialog that names the changes that failed while the window was closing.
    NotSavedTitle,
    /// Compare is zoomed past the preview of `files` and no full-resolution image can be shown.
    PreviewOnly {
        files: &'a str,
    },
    /// The on/off entry of the menu.
    RatingSwitch,
    /// The menu entry that saves CPU and RAM by preloading less.
    LowResourceSwitch,
    /// The menu entry that switches Basic mode.
    BasicModeSwitch,
    /// Basic mode was asked for while a job runs.
    BasicModeBusy,
    /// The on/off switch could not be kept.
    SwitchNotSaved {
        detail: &'a str,
    },
    /// The menu entry that also writes into JPEG files.
    JpegSwitch,
    /// That switch could not be kept.
    JpegSwitchNotSaved {
        detail: &'a str,
    },
    /// The submenu of the rating commands.
    RatingMenu,
    /// Menu entry for a rating of no stars.
    NoRating,
    /// Menu entry for `1..=5` stars.
    Stars(u8),
    Picked,
    Rejected,
    /// Menu entry that clears the flag.
    Unflagged,
    Red,
    Yellow,
    Green,
    Blue,
    /// Menu entry that clears the colour label.
    NoLabel,
    /// No photo matches the filter (any more), so it was dropped.
    FilterDropped,
    /// The submenu of filtering and sorting.
    LibraryMenu,
    /// How many photos of the folder the filter shows.
    Shown {
        shown: usize,
        total: usize,
    },
    /// Progress of reading the values the menu lists.
    Reading {
        read: usize,
        total: usize,
    },
    ReadValues,
    ClearFilter,
    /// Values a facet submenu does not list.
    MoreValues {
        count: usize,
    },
    Camera,
    Lens,
    Iso,
    CaptureDate,
    MissingExif,
    Flag,
    ColourLabel,
    /// Facet value: no stars.
    Unrated,
    /// Facet value: marked as neither pick nor reject.
    NotFlagged,
    /// Facet value: the file says nothing about the flag.
    FlagNotRecorded,
    /// Facet value: no colour label.
    NotLabeled,
    /// The title of the keyword facet of the filter.
    KeywordFacet,
    /// The facet value for photos without a keyword.
    NoKeywords,
    SortMenu,
    FolderOrder,
    FileName,
    Descending,
    /// Duplicate cleanup under a filter looked at the shown photos only.
    CleanupShownOnly {
        shown: usize,
        total: usize,
    },
    /// The photo was marked for the next survey; `count` marks now.
    SurveyMarked {
        count: usize,
    },
    /// The survey mark was taken away; `count` marks are left.
    SurveyUnmarked {
        count: usize,
    },
    /// Four photos are marked already.
    SurveyMarksFull,
    /// The survey cannot open: fewer than two photos to show. `mark_key`: `S` still marks, so the sentence names it.
    SurveyNeedsTwo {
        mark_key: bool,
    },
    /// The status line of edit mode: the chosen parameter and its value, as
    /// [`EditParam::value`] gives it.
    EditValue {
        param: EditParam,
        value: i32,
    },
    /// Edit mode could not open the photo.
    EditUnavailable {
        file: &'a str,
        detail: &'a str,
    },
    /// The edit of `file` could not be stored.
    EditNotSaved {
        file: &'a str,
        detail: &'a str,
    },
    /// The submenu of collections.
    Collections,
    /// The collection of the `B` key.
    QuickCollection,
    AddOrRemove,
    ShowOnly,
    NewCollection,
    /// The title of the name box of [`NewCollection`](Self::NewCollection).
    NewCollectionTitle,
    RenameCollection,
    DeleteCollection,
    CollectionNameLabel,
    DeleteCollectionQuestion {
        name: &'a str,
    },
    /// A toggle of a collection another window deleted or renamed.
    CollectionGone {
        name: &'a str,
    },
    CollectionExists {
        name: &'a str,
    },
    CollectionAdded {
        name: &'a str,
        file: &'a str,
    },
    CollectionRemoved {
        name: &'a str,
        file: &'a str,
    },
    CollectionsNotSaved {
        detail: &'a str,
    },
    /// The submenu and the panel of quick edit.
    QuickEdit,
    /// One row of the edit panel.
    EditPanelRow {
        param: EditParam,
        value: i32,
    },
    /// The switch that develops a RAW from its sensor data.
    RawSwitch,
    /// One row of the RAW panel.
    RawRow {
        field: RawField,
        value: i32,
    },
    /// The tooltip of the switch: what it costs.
    RawCost,
    /// The switch is disabled; `reason` is that of the decoder.
    RawUnavailable {
        reason: &'a str,
    },
    /// The JPEG of a RAW pair is shown.
    RawPairHint,
    /// The switch of the lens profile inside a DNG.
    LensProfileSwitch,
    /// Its tooltip.
    LensProfileTip,
    /// Why the profile of the file is not used.
    LensProfileRefused(ProfileRefusal),
    /// The switch of the lens database.
    LensDatabaseSwitch,
    /// The lens the database found.
    LensDatabaseName {
        name: &'a str,
    },
    /// The photo is being looked up.
    LensDatabaseLooking,
    /// Why the database gives no profile.
    LensDatabaseRefused(LensRefusal),
    /// A found lens, on a picture the camera made.
    LensDatabaseCameraCorrected,
    /// The switch is on, but the profile inside the file goes first.
    LensDatabaseFileProfile,
    /// The preview is shown while the sensor data is decoded.
    RawDeveloping,
    /// The full view is made from reduced sensor data.
    RawReduced,
    /// The preview is shown: the sensor data gave no picture, for `reason`.
    RawFailed {
        reason: &'a str,
    },
    /// The reason of a photo whose stored noise reduction picture cannot be mixed in; also of its refused export.
    RawNoiseLost,
    /// The whole line of that photo where "Make again" is at hand; short enough for the RAW panel.
    RawNoiseRemake,
    /// Menu entry that opens and closes edit mode.
    EditModeEntry,
    CopyEdit,
    PasteEdit,
    /// Menu entry that pastes only the lens correction.
    PasteLens,
    SavePreset,
    /// The title of the name box of [`SavePreset`](Self::SavePreset) and of the replace question.
    SavePresetTitle,
    ApplyPreset,
    PresetNameLabel,
    ReplacePresetQuestion {
        name: &'a str,
    },
    EditCopied,
    PresetSaved {
        name: &'a str,
    },
    PresetNotSaved {
        name: &'a str,
        detail: &'a str,
    },
    PresetNameInvalid,
    /// Why a preset was not saved when the replace question cannot be asked.
    PresetNameTaken,
    PresetsNotRead {
        detail: &'a str,
    },
    /// The JPEG export (plan PR E6).
    Export(ExportText<'a>),
}

/// The sentences of the JPEG export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportText<'a> {
    /// The submenu.
    Menu,
    Run,
    Cancel,
    Quality,
    LongestSide,
    /// Menu entry that keeps the size of the photo.
    OriginalSize,
    Reading {
        file: &'a str,
    },
    Processing {
        file: &'a str,
    },
    Writing {
        file: &'a str,
    },
    /// `name` is the new file, `size` its size with a unit.
    Done {
        name: &'a str,
        width: i32,
        height: i32,
        size: &'a str,
        /// The pixels are only the preview embedded in a RAW.
        preview_only: bool,
    },
    Canceled,
    /// A second export was asked for.
    Busy,
    /// The window close waits for the cancelled export.
    Closing,
    /// `reason` is one of the sentences below (or `PhotoMissing`).
    Failed {
        file: &'a str,
        reason: &'a str,
    },
    EditUnreadable,
    ReducedOnly,
    SourcePath,
    NoFreeName,
    DecodeFailed {
        detail: &'a str,
    },
    ProcessFailed {
        detail: &'a str,
    },
    WriteFailed {
        detail: &'a str,
    },
}

fn export_english(text: ExportText<'_>) -> String {
    match text {
        ExportText::Menu => "Export".to_owned(),
        ExportText::Run => "Export as JPEG".to_owned(),
        ExportText::Cancel => "Cancel export".to_owned(),
        ExportText::Quality => "JPEG quality".to_owned(),
        ExportText::LongestSide => "Longest side".to_owned(),
        ExportText::OriginalSize => "Original size".to_owned(),
        ExportText::Reading { file } => format!("Exporting {file}: reading..."),
        ExportText::Processing { file } => format!("Exporting {file}: processing..."),
        ExportText::Writing { file } => format!("Exporting {file}: writing..."),
        ExportText::Done {
            name,
            width,
            height,
            size,
            preview_only,
        } => {
            let note = if preview_only {
                " Only the RAW's embedded preview was exported, not the full picture."
            } else {
                ""
            };
            format!("Exported {name} ({width} × {height}, {size}) to the Export folder.{note}")
        }
        ExportText::Canceled => "Export cancelled.".to_owned(),
        ExportText::Busy => "An export is already running. Press Esc to cancel it.".to_owned(),
        ExportText::Closing => "Cancelling the export before closing...".to_owned(),
        ExportText::Failed { file, reason } => format!("{file} was not exported: {reason}"),
        ExportText::EditUnreadable => "the photo or its saved edit (edits.json) could not be read.".to_owned(),
        ExportText::ReducedOnly => "only a reduced picture of this photo can be decoded.".to_owned(),
        ExportText::SourcePath => "no file name can be made from the photo's name.".to_owned(),
        ExportText::NoFreeName => "no free file name is left in the Export folder.".to_owned(),
        ExportText::DecodeFailed { detail } => format!("the photo could not be decoded ({detail})."),
        ExportText::ProcessFailed { detail } => format!("the picture could not be prepared ({detail})."),
        ExportText::WriteFailed { detail } => format!("the file could not be written ({detail})."),
    }
}

fn export_vietnamese(text: ExportText<'_>) -> String {
    match text {
        ExportText::Menu => "Xuất ảnh".to_owned(),
        ExportText::Run => "Xuất thành JPEG".to_owned(),
        ExportText::Cancel => "Hủy xuất ảnh".to_owned(),
        ExportText::Quality => "Chất lượng JPEG".to_owned(),
        ExportText::LongestSide => "Cạnh dài nhất".to_owned(),
        ExportText::OriginalSize => "Kích thước gốc".to_owned(),
        ExportText::Reading { file } => format!("Đang xuất {file}: đang đọc ảnh..."),
        ExportText::Processing { file } => format!("Đang xuất {file}: đang xử lý..."),
        ExportText::Writing { file } => format!("Đang xuất {file}: đang ghi tệp..."),
        ExportText::Done {
            name,
            width,
            height,
            size,
            preview_only,
        } => {
            let note = if preview_only {
                " Đây chỉ là bản xem trước nhúng trong RAW, không phải ảnh đầy đủ."
            } else {
                ""
            };
            format!("Đã xuất {name} ({width} × {height}, {size}) vào thư mục Export.{note}")
        }
        ExportText::Canceled => "Đã hủy xuất ảnh.".to_owned(),
        ExportText::Busy => "Đang xuất một ảnh. Nhấn Esc để hủy.".to_owned(),
        ExportText::Closing => "Đang hủy xuất ảnh trước khi đóng...".to_owned(),
        ExportText::Failed { file, reason } => format!("Chưa xuất được {file}: {reason}"),
        ExportText::EditUnreadable => "không đọc được ảnh hoặc chỉnh sửa đã lưu (edits.json).".to_owned(),
        ExportText::ReducedOnly => "chỉ giải mã được bản thu nhỏ của ảnh này.".to_owned(),
        ExportText::SourcePath => "không tạo được tên tệp từ tên ảnh.".to_owned(),
        ExportText::NoFreeName => "thư mục Export không còn tên trống.".to_owned(),
        ExportText::DecodeFailed { detail } => format!("không giải mã được ảnh ({detail})."),
        ExportText::ProcessFailed { detail } => format!("không xử lý được ảnh ({detail})."),
        ExportText::WriteFailed { detail } => format!("không ghi được tệp ({detail})."),
    }
}

/// `+0.50` for exposure (stored in hundredths of an EV), `+5` for the other tone values and the crop offsets, `90.0%`
/// for the crop size, `+1.20°` for the straighten angle (stored in hundredths of a degree), `3:2` for a crop ratio
/// (`original` and `custom` name the two without numbers). Sharpening and noise values have no sign; the radius is
/// shown in pixels, the midpoint of the corner light as `0..=100`.
fn edit_number(param: EditParam, value: i32, original: &str, custom: &str) -> String {
    let sign = match value {
        0 => "",
        1.. => "+",
        _ => "-",
    };
    let magnitude = value.unsigned_abs();
    match param {
        EditParam::Exposure => format!("{sign}{}.{:02}", magnitude / 100, magnitude % 100),
        EditParam::Temperature
        | EditParam::Tint
        | EditParam::Contrast
        | EditParam::Highlights
        | EditParam::Shadows
        | EditParam::Whites
        | EditParam::Blacks
        | EditParam::Vibrance
        | EditParam::Saturation
        | EditParam::Clarity
        | EditParam::Texture
        | EditParam::Dehaze
        | EditParam::CurveLow
        | EditParam::CurveMiddle
        | EditParam::CurveHigh
        | EditParam::Mix(..)
        | EditParam::VignetteAmount
        | EditParam::VignetteMidpoint
        | EditParam::VignetteFeather
        | EditParam::Distortion
        | EditParam::RedFringe
        | EditParam::BlueFringe
        | EditParam::CornerLight
        | EditParam::CropX
        | EditParam::CropY => {
            format!("{sign}{magnitude}")
        }
        // Only a mask has a sharpening or noise value below 0.
        EditParam::Sharpen | EditParam::NoiseLuminance if value < 0 => format!("-{magnitude}"),
        EditParam::Sharpen
        | EditParam::SharpenThreshold
        | EditParam::NoiseLuminance
        | EditParam::NoiseColor
        | EditParam::Defringe => magnitude.to_string(),
        EditParam::CornerMidpoint => value.saturating_add(LENS_MIDPOINT_LIMIT).to_string(),
        EditParam::SharpenRadius => {
            let tenths = value.saturating_add(10).max(0);
            format!("{}.{} px", tenths / 10, tenths % 10)
        }
        EditParam::CropSize => format!("{}.{}%", magnitude / 10, magnitude % 10),
        EditParam::Straighten => format!("{sign}{}.{:02}°", magnitude / 100, magnitude % 100),
        EditParam::CropRatio => match usize::try_from(value).ok().and_then(|at| CROP_RATIOS.get(at)) {
            Some(&(0, 0)) => original.to_owned(),
            Some(&(width, height)) => format!("{width}:{height}"),
            None => custom.to_owned(),
        },
    }
}

/// The value whose way of writing a number a sensor value takes.
fn raw_number_of(field: RawField) -> EditParam {
    match field {
        RawField::Exposure => EditParam::Exposure,
        RawField::Temperature => EditParam::Temperature,
        RawField::Tint => EditParam::Tint,
        RawField::Recovery => EditParam::Sharpen,
    }
}

fn english_number(param: EditParam, value: i32) -> String {
    edit_number(param, value, "Original", "Custom")
}

fn vietnamese_number(param: EditParam, value: i32) -> String {
    edit_number(param, value, "Gốc", "Tùy chỉnh")
}

/// The names of the colour mix values: hue, saturation and luminance, each in the order of [`MixBand::index`].
const ENGLISH_MIX: [[&str; 8]; 3] = [
    [
        "Red hue",
        "Orange hue",
        "Yellow hue",
        "Green hue",
        "Aqua hue",
        "Blue hue",
        "Purple hue",
        "Magenta hue",
    ],
    [
        "Red saturation",
        "Orange saturation",
        "Yellow saturation",
        "Green saturation",
        "Aqua saturation",
        "Blue saturation",
        "Purple saturation",
        "Magenta saturation",
    ],
    [
        "Red luminance",
        "Orange luminance",
        "Yellow luminance",
        "Green luminance",
        "Aqua luminance",
        "Blue luminance",
        "Purple luminance",
        "Magenta luminance",
    ],
];

const VIETNAMESE_MIX: [[&str; 8]; 3] = [
    [
        "Tông màu đỏ",
        "Tông màu cam",
        "Tông màu vàng",
        "Tông màu xanh lá",
        "Tông màu xanh lơ",
        "Tông màu xanh dương",
        "Tông màu tím",
        "Tông màu hồng sen",
    ],
    [
        "Bão hoà đỏ",
        "Bão hoà cam",
        "Bão hoà vàng",
        "Bão hoà xanh lá",
        "Bão hoà xanh lơ",
        "Bão hoà xanh dương",
        "Bão hoà tím",
        "Bão hoà hồng sen",
    ],
    [
        "Độ sáng đỏ",
        "Độ sáng cam",
        "Độ sáng vàng",
        "Độ sáng xanh lá",
        "Độ sáng xanh lơ",
        "Độ sáng xanh dương",
        "Độ sáng tím",
        "Độ sáng hồng sen",
    ],
];

fn mix_name(names: &[[&'static str; 8]; 3], axis: MixAxis, band: MixBand) -> &'static str {
    let [hue, saturation, luminance] = names;
    let names = match axis {
        MixAxis::Hue => hue,
        MixAxis::Saturation => saturation,
        MixAxis::Luminance => luminance,
    };
    names[band.index()]
}

fn english_param(param: EditParam) -> &'static str {
    match param {
        EditParam::Mix(axis, band) => mix_name(&ENGLISH_MIX, axis, band),
        EditParam::Sharpen => "Sharpening",
        EditParam::SharpenRadius => "Sharpening radius",
        EditParam::SharpenThreshold => "Sharpening threshold",
        EditParam::NoiseLuminance => "Noise reduction",
        EditParam::NoiseColor => "Colour noise reduction",
        EditParam::VignetteAmount => "Vignette",
        EditParam::VignetteMidpoint => "Vignette midpoint",
        EditParam::VignetteFeather => "Vignette softness",
        EditParam::Distortion => "Distortion",
        EditParam::RedFringe => "Red/cyan edges",
        EditParam::BlueFringe => "Blue/yellow edges",
        EditParam::CornerLight => "Corner brightness",
        EditParam::CornerMidpoint => "Midpoint",
        EditParam::Defringe => "Purple fringe",
        EditParam::Exposure => "Exposure",
        EditParam::Temperature => "Temperature",
        EditParam::Tint => "Tint",
        EditParam::Contrast => "Contrast",
        EditParam::Highlights => "Highlights",
        EditParam::Shadows => "Shadows",
        EditParam::Whites => "Whites",
        EditParam::Blacks => "Blacks",
        EditParam::Vibrance => "Vibrance",
        EditParam::Saturation => "Saturation",
        EditParam::Clarity => "Local contrast",
        EditParam::Texture => "Surface detail",
        EditParam::Dehaze => "Haze removal",
        EditParam::CurveLow => "Curve 25%",
        EditParam::CurveMiddle => "Curve 50%",
        EditParam::CurveHigh => "Curve 75%",
        EditParam::CropRatio => "Crop ratio",
        EditParam::CropSize => "Crop size",
        EditParam::CropX => "Crop left-right",
        EditParam::CropY => "Crop up-down",
        EditParam::Straighten => "Straighten",
    }
}

fn vietnamese_param(param: EditParam) -> &'static str {
    match param {
        EditParam::Mix(axis, band) => mix_name(&VIETNAMESE_MIX, axis, band),
        EditParam::Sharpen => "Làm nét",
        EditParam::SharpenRadius => "Bán kính làm nét",
        EditParam::SharpenThreshold => "Ngưỡng làm nét",
        EditParam::NoiseLuminance => "Khử nhiễu độ sáng",
        EditParam::NoiseColor => "Khử nhiễu màu",
        EditParam::VignetteAmount => "Tối góc",
        EditParam::VignetteMidpoint => "Điểm giữa tối góc",
        EditParam::VignetteFeather => "Độ mềm tối góc",
        EditParam::Distortion => "Méo hình",
        EditParam::RedFringe => "Viền đỏ/lục lam",
        EditParam::BlueFringe => "Viền xanh dương/vàng",
        EditParam::CornerLight => "Độ sáng góc",
        EditParam::CornerMidpoint => "Điểm giữa",
        EditParam::Defringe => "Viền tím",
        EditParam::Exposure => "Phơi sáng",
        EditParam::Temperature => "Nhiệt độ màu",
        EditParam::Tint => "Sắc độ",
        EditParam::Contrast => "Tương phản",
        EditParam::Highlights => "Vùng sáng",
        EditParam::Shadows => "Vùng tối",
        EditParam::Whites => "Điểm trắng",
        EditParam::Blacks => "Điểm đen",
        EditParam::Vibrance => "Độ rực",
        EditParam::Saturation => "Độ bão hoà",
        EditParam::Clarity => "Tương phản cục bộ",
        EditParam::Texture => "Chi tiết bề mặt",
        EditParam::Dehaze => "Khử mù",
        EditParam::CurveLow => "Đường cong 25%",
        EditParam::CurveMiddle => "Đường cong 50%",
        EditParam::CurveHigh => "Đường cong 75%",
        EditParam::CropRatio => "Tỷ lệ cắt",
        EditParam::CropSize => "Cỡ khung cắt",
        EditParam::CropX => "Vị trí cắt ngang",
        EditParam::CropY => "Vị trí cắt dọc",
        EditParam::Straighten => "Chỉnh thẳng",
    }
}

fn english_place(place: Place) -> &'static str {
    match place {
        Place::Sidecar => "the .xmp file",
        Place::Jpeg => "the JPEG",
    }
}

fn vietnamese_place(place: Place) -> &'static str {
    match place {
        Place::Sidecar => "tệp .xmp",
        Place::Jpeg => "tệp ảnh JPEG",
    }
}

fn english_value(value: ValueText) -> &'static str {
    match value {
        ValueText::Rating => "Rating",
        ValueText::Flag => "Flag",
        ValueText::Label => "Colour label",
        ValueText::Keywords => "Keywords",
        ValueText::Info => "Photo information",
    }
}

fn vietnamese_value(value: ValueText) -> &'static str {
    match value {
        ValueText::Rating => "số sao",
        ValueText::Flag => "cờ",
        ValueText::Label => "nhãn màu",
        ValueText::Keywords => "từ khoá",
        ValueText::Info => "thông tin ảnh",
    }
}

fn capitalized(text: &str) -> String {
    let mut letters = text.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// The English sentence.
pub fn english(text: FeatureText<'_>) -> String {
    match text {
        FeatureText::NotSaved { value, file, reason } => {
            format!("{} of {file} was not saved: {reason}", english_value(value))
        }
        FeatureText::Undone { value, file } => format!("{} of {file} was undone.", english_value(value)),
        FeatureText::NotUndone { value, file, reason } => {
            format!("{} of {file} was not undone: {reason}", english_value(value))
        }
        FeatureText::ChangedSince => "the value has been changed since, so it was left as it is.".to_owned(),
        FeatureText::OldValueUnknown => "the earlier value is not one this app can write.".to_owned(),
        FeatureText::LoneJpeg => {
            "a JPEG without a RAW file of the same name is changed only when \"Write ratings into \
             JPEG files\" is on in the Tools menu. The photo was not changed."
                .to_owned()
        }
        FeatureText::JpegSwitchedOff => {
            "writing into JPEG files is switched off, so the photo file was not changed.".to_owned()
        }
        FeatureText::JpegKept { detail } => format!("the JPEG was left as it is ({detail})."),
        FeatureText::JpegReadOnly => "the JPEG file is read-only.".to_owned(),
        FeatureText::JpegBusy => "another program is changing the JPEG file.".to_owned(),
        FeatureText::JpegNoBackup { detail } => format!("no backup of the JPEG's metadata could be made ({detail})."),
        FeatureText::JpegStranded { kept, detail } => {
            format!("the JPEG could not be replaced safely ({detail}). A full copy of the photo is kept in {kept}.")
        }
        FeatureText::PartlySaved {
            value,
            file,
            saved,
            reason,
        } => format!(
            "{} of {file} was saved only in {}: {reason}",
            english_value(value),
            english_place(saved)
        ),
        FeatureText::PartlyUndone {
            value,
            file,
            saved,
            reason,
        } => format!(
            "{} of {file} was undone only in {}: {reason}",
            english_value(value),
            english_place(saved)
        ),
        FeatureText::ReadOnlyFormat => "this file format is read-only.".to_owned(),
        FeatureText::SettingsNotUnderstood => {
            "the settings file of ratings and keywords cannot be read, is damaged or is from a newer version."
                .to_owned()
        }
        FeatureText::SwitchedOff => "ratings and keywords are switched off.".to_owned(),
        FeatureText::SidecarOfAnotherImage => "the sidecar with this name belongs to another image.".to_owned(),
        FeatureText::ReadOnlySidecar => "the sidecar is read-only.".to_owned(),
        FeatureText::PhotoMissing => "the photo no longer exists.".to_owned(),
        FeatureText::AmbiguousSidecar => "several sidecars differ only in letter case.".to_owned(),
        FeatureText::SidecarBusy => "another program is changing the sidecar.".to_owned(),
        FeatureText::BadSidecar { detail } => format!("the sidecar was left as it is ({detail})."),
        FeatureText::NoBackup { detail } => format!("no backup of the sidecar could be made ({detail})."),
        FeatureText::Failed { detail } => format!("{detail}."),
        FeatureText::Stranded { kept, detail } => {
            format!("the sidecar could not be replaced ({detail}). Its content is kept in {kept}.")
        }
        FeatureText::ActionNotRun => {
            "Not done: the photo these keys were meant for could not be told for sure, so they were skipped.".to_owned()
        }
        FeatureText::AdvanceHeld => "Set. Staying on this photo: a file command is still waiting for it.".to_owned(),
        FeatureText::NotSavedTitle => "Not saved".to_owned(),
        FeatureText::PreviewOnly { files } => format!("Preview only: {files}"),
        FeatureText::RatingSwitch => "Rating, flags and labels".to_owned(),
        FeatureText::LowResourceSwitch => "Save CPU and RAM".to_owned(),
        FeatureText::BasicModeSwitch => "Basic mode".to_owned(),
        FeatureText::BasicModeBusy => "Wait for the running job to finish, then switch to Basic mode.".to_owned(),
        FeatureText::JpegSwitch => "Write ratings into JPEG files (changes the photo file)".to_owned(),
        FeatureText::JpegSwitchNotSaved { detail } => format!("The JPEG rating switch was not saved ({detail})."),
        FeatureText::SwitchNotSaved { detail } => format!("The rating switch was not saved ({detail})."),
        FeatureText::RatingMenu => "Rating".to_owned(),
        FeatureText::NoRating => "No rating".to_owned(),
        FeatureText::Stars(1) => "1 star".to_owned(),
        FeatureText::Stars(stars) => format!("{stars} stars"),
        FeatureText::Picked => "Pick".to_owned(),
        FeatureText::Rejected => "Reject".to_owned(),
        FeatureText::Unflagged => "No flag".to_owned(),
        FeatureText::Red => "Red".to_owned(),
        FeatureText::Yellow => "Yellow".to_owned(),
        FeatureText::Green => "Green".to_owned(),
        FeatureText::Blue => "Blue".to_owned(),
        FeatureText::NoLabel => "No colour label".to_owned(),
        FeatureText::FilterDropped => "No photo matches the filter, so all photos are shown.".to_owned(),
        FeatureText::LibraryMenu => "Filter and sort".to_owned(),
        FeatureText::Shown { shown, total } => format!("{shown}/{total} shown"),
        FeatureText::Reading { read, total } => format!("Reading photo information: {read}/{total}"),
        FeatureText::ReadValues => "Read photo information".to_owned(),
        FeatureText::ClearFilter => "Clear filter and sort".to_owned(),
        FeatureText::MoreValues { count } => format!("{count} more not listed"),
        FeatureText::Camera => "Camera".to_owned(),
        FeatureText::Lens => "Lens".to_owned(),
        FeatureText::Iso => "ISO".to_owned(),
        FeatureText::CaptureDate => "Capture date".to_owned(),
        FeatureText::MissingExif => "Without EXIF".to_owned(),
        FeatureText::Flag => "Flag".to_owned(),
        FeatureText::ColourLabel => "Colour label".to_owned(),
        FeatureText::Unrated => "Unrated".to_owned(),
        FeatureText::NotFlagged => "Unflagged".to_owned(),
        FeatureText::FlagNotRecorded => "Flag not recorded".to_owned(),
        FeatureText::NotLabeled => "Without label".to_owned(),
        FeatureText::KeywordFacet => "Keyword".to_owned(),
        FeatureText::NoKeywords => "No keywords".to_owned(),
        FeatureText::SortMenu => "Sort by".to_owned(),
        FeatureText::FolderOrder => "Folder order".to_owned(),
        FeatureText::FileName => "File name".to_owned(),
        FeatureText::Descending => "Descending".to_owned(),
        FeatureText::CleanupShownOnly { shown, total } => {
            format!("Only the {shown} of {total} photos the filter shows were checked.")
        }
        FeatureText::SurveyMarked { count } => format!("Marked for survey ({count} of 4)."),
        FeatureText::SurveyUnmarked { count } => format!("Survey mark removed ({count} of 4)."),
        FeatureText::SurveyMarksFull => "Four photos are marked already.".to_owned(),
        FeatureText::SurveyNeedsTwo { mark_key: true } => {
            "A survey needs two photos: mark them with S, or go to a photo that has one after it.".to_owned()
        }
        FeatureText::SurveyNeedsTwo { mark_key: false } => {
            "A survey needs two photos: go to a photo that has one after it.".to_owned()
        }
        FeatureText::EditValue { param, value } => {
            format!("Edit: {} {}", english_param(param), english_number(param, value))
        }
        FeatureText::EditUnavailable { file, detail } => format!("{file} cannot be edited now ({detail})."),
        FeatureText::EditNotSaved { file, detail } => format!("The edit of {file} was not saved ({detail})."),
        FeatureText::Collections => "Collections".to_owned(),
        FeatureText::QuickCollection => "Quick Collection".to_owned(),
        FeatureText::AddOrRemove => "Add or remove this photo".to_owned(),
        FeatureText::ShowOnly => "Show only".to_owned(),
        FeatureText::NewCollection => "New collection…".to_owned(),
        FeatureText::NewCollectionTitle => "New collection".to_owned(),
        FeatureText::RenameCollection => "Rename collection".to_owned(),
        FeatureText::DeleteCollection => "Delete collection".to_owned(),
        FeatureText::CollectionNameLabel => "Name:".to_owned(),
        FeatureText::DeleteCollectionQuestion { name } => {
            format!("Delete the collection \"{name}\"? The photos stay.")
        }
        FeatureText::CollectionExists { name } => format!("A collection named \"{name}\" already exists."),
        FeatureText::CollectionGone { name } => format!("There is no collection named \"{name}\" any more."),
        FeatureText::CollectionAdded { name, file } => format!("{file} was added to {name}."),
        FeatureText::CollectionRemoved { name, file } => format!("{file} was removed from {name}."),
        FeatureText::CollectionsNotSaved { detail } => format!("Collections were not saved: {detail}."),
        FeatureText::QuickEdit => "Quick edit".to_owned(),
        FeatureText::EditPanelRow { param, value } => {
            format!("{} {}", english_param(param), english_number(param, value))
        }
        FeatureText::RawSwitch => "Develop from sensor data".to_owned(),
        FeatureText::RawRow { field, value } => {
            let name = match field {
                RawField::Exposure => "Sensor exposure",
                RawField::Temperature => "Sensor temperature",
                RawField::Tint => "Sensor tint",
                RawField::Recovery => "Highlight recovery",
            };
            format!("{name} {}", english_number(raw_number_of(field), value))
        }
        FeatureText::RawCost => {
            "Decodes the sensor data of the RAW: a few seconds and several hundred MB of memory.".to_owned()
        }
        FeatureText::RawUnavailable { reason } => format!("Not available: {reason}"),
        FeatureText::RawPairHint => "To develop from sensor data, show the RAW of this pair.".to_owned(),
        FeatureText::LensDatabaseSwitch => "Correct with the lens database".to_owned(),
        FeatureText::LensDatabaseName { name } => format!("Lens: {name}"),
        FeatureText::LensDatabaseLooking => "Looking up the lens...".to_owned(),
        FeatureText::LensDatabaseRefused(reason) => match reason {
            LensRefusal::Unreadable => "The photo could not be read.",
            LensRefusal::NotInstalled => "The lens data is not installed.",
            LensRefusal::NoCamera => "The camera of this photo is not known.",
            LensRefusal::NoLensName => "The photo names no lens.",
            LensRefusal::UnknownLens => "The lens is not in the data.",
            LensRefusal::Ambiguous => "Several lenses fit.",
            LensRefusal::OutsideFocal => "The data does not cover this focal length.",
            LensRefusal::NotRectilinear => "Not a rectilinear lens.",
            LensRefusal::SmallerSensor => "The lens was only measured on a smaller sensor.",
        }
        .to_owned(),
        FeatureText::LensDatabaseCameraCorrected => "The camera may already have corrected this picture.".to_owned(),
        FeatureText::LensDatabaseFileProfile => "Not used: the lens profile in the file is on.".to_owned(),
        FeatureText::LensProfileSwitch => "Use the lens profile in the file".to_owned(),
        FeatureText::LensProfileTip => {
            "Corrects distortion and corner light as the DNG file describes them, before the sliders.".to_owned()
        }
        FeatureText::LensProfileRefused(reason) => {
            let reason = match reason {
                ProfileRefusal::Unreadable => "the file could not be read",
                ProfileRefusal::Damaged => "its data is damaged",
                ProfileRefusal::TooLarge => "its data is too large",
                ProfileRefusal::Unsupported => "it needs a correction this program does not do",
                ProfileRefusal::Tangential => "it corrects a tilted lens",
                ProfileRefusal::OffCentre => "its centre is not the middle of the photo",
                ProfileRefusal::Size => "it was made for another picture size",
                ProfileRefusal::Values => "it holds values that cannot be right",
            };
            format!("Lens profile not used: {reason}.")
        }
        FeatureText::RawDeveloping => "Developing from sensor data, the preview is shown meanwhile…".to_owned(),
        FeatureText::RawReduced => "Shown from reduced sensor data; an export uses the full size.".to_owned(),
        FeatureText::RawFailed { reason } => {
            format!("Not developed from sensor data, the preview is shown: {reason}")
        }
        FeatureText::RawNoiseLost => NOISE_BASE_LOST.to_owned(),
        FeatureText::RawNoiseRemake => "Noise reduction picture lost: use Make again".to_owned(),
        FeatureText::EditModeEntry => "Edit mode".to_owned(),
        FeatureText::CopyEdit => "Copy edit settings".to_owned(),
        FeatureText::PasteEdit => "Paste edit settings".to_owned(),
        FeatureText::PasteLens => "Paste lens correction".to_owned(),
        FeatureText::SavePreset => "Save as preset…".to_owned(),
        FeatureText::SavePresetTitle => "Save preset".to_owned(),
        FeatureText::ApplyPreset => "Apply preset".to_owned(),
        FeatureText::PresetNameLabel => "Preset name:".to_owned(),
        FeatureText::ReplacePresetQuestion { name } => format!("Replace the preset \"{name}\"?"),
        FeatureText::EditCopied => "Edit settings copied.".to_owned(),
        FeatureText::PresetSaved { name } => format!("Preset \"{name}\" saved."),
        FeatureText::PresetNotSaved { name, detail } => format!("The preset \"{name}\" was not saved ({detail})."),
        FeatureText::PresetNameInvalid => "A preset name has 1 to 64 characters.".to_owned(),
        FeatureText::PresetNameTaken => "the name is already used".to_owned(),
        FeatureText::PresetsNotRead { detail } => format!("The presets could not be read ({detail})."),
        FeatureText::Export(text) => export_english(text),
    }
}

/// The Vietnamese sentence.
pub fn vietnamese(text: FeatureText<'_>) -> String {
    match text {
        FeatureText::NotSaved { value, file, reason } => {
            format!("Chưa lưu được {} của {file}: {reason}", vietnamese_value(value))
        }
        FeatureText::Undone { value, file } => format!("Đã hoàn tác {} của {file}.", vietnamese_value(value)),
        FeatureText::NotUndone { value, file, reason } => {
            format!("Chưa hoàn tác được {} của {file}: {reason}", vietnamese_value(value))
        }
        FeatureText::ChangedSince => "giá trị đã bị thay đổi sau đó nên được giữ nguyên.".to_owned(),
        FeatureText::OldValueUnknown => "giá trị trước đó không phải loại ứng dụng ghi được.".to_owned(),
        FeatureText::LoneJpeg => "ảnh JPEG không có tệp RAW cùng tên chỉ thay đổi được khi bật \"Ghi xếp hạng vào \
             tệp JPEG\" trong menu Công cụ. Ảnh không bị thay đổi."
            .to_owned(),
        FeatureText::JpegSwitchedOff => "đang tắt ghi vào tệp JPEG nên tệp ảnh không bị thay đổi.".to_owned(),
        FeatureText::JpegKept { detail } => format!("tệp ảnh JPEG được giữ nguyên ({detail})."),
        FeatureText::JpegReadOnly => "tệp ảnh JPEG đang ở chế độ chỉ đọc.".to_owned(),
        FeatureText::JpegBusy => "một chương trình khác đang thay đổi tệp ảnh JPEG.".to_owned(),
        FeatureText::JpegNoBackup { detail } => format!("không sao lưu được siêu dữ liệu của tệp ảnh ({detail})."),
        FeatureText::JpegStranded { kept, detail } => format!(
            "không thay được tệp ảnh một cách an toàn ({detail}). Một bản đầy đủ của ảnh đang nằm trong {kept}."
        ),
        FeatureText::PartlySaved {
            value,
            file,
            saved,
            reason,
        } => format!(
            "{} của {file} chỉ được lưu vào {}: {reason}",
            capitalized(vietnamese_value(value)),
            vietnamese_place(saved)
        ),
        FeatureText::PartlyUndone {
            value,
            file,
            saved,
            reason,
        } => format!(
            "{} của {file} chỉ được hoàn tác trong {}: {reason}",
            capitalized(vietnamese_value(value)),
            vietnamese_place(saved)
        ),
        FeatureText::ReadOnlyFormat => "định dạng tệp này chỉ đọc được.".to_owned(),
        FeatureText::SettingsNotUnderstood => {
            "không đọc được tệp cài đặt xếp hạng và từ khoá, tệp bị hỏng hoặc thuộc phiên bản mới hơn.".to_owned()
        }
        FeatureText::SwitchedOff => "chức năng xếp hạng và từ khoá đang tắt.".to_owned(),
        FeatureText::SidecarOfAnotherImage => "tệp đi kèm mang tên này thuộc về một ảnh khác.".to_owned(),
        FeatureText::ReadOnlySidecar => "tệp đi kèm đang ở chế độ chỉ đọc.".to_owned(),
        FeatureText::PhotoMissing => "ảnh không còn tồn tại.".to_owned(),
        FeatureText::AmbiguousSidecar => "có nhiều tệp đi kèm chỉ khác nhau chữ hoa, chữ thường.".to_owned(),
        FeatureText::SidecarBusy => "một chương trình khác đang thay đổi tệp đi kèm.".to_owned(),
        FeatureText::BadSidecar { detail } => format!("tệp đi kèm được giữ nguyên ({detail})."),
        FeatureText::NoBackup { detail } => format!("không sao lưu được tệp đi kèm ({detail})."),
        FeatureText::Failed { detail } => format!("{detail}."),
        FeatureText::Stranded { kept, detail } => {
            format!("không thay được tệp đi kèm ({detail}). Nội dung của nó đang nằm trong {kept}.")
        }
        FeatureText::ActionNotRun => {
            "Chưa thực hiện: không chắc các phím này dành cho ảnh nào nên đã bỏ qua.".to_owned()
        }
        FeatureText::AdvanceHeld => "Đã gán. Chưa sang ảnh sau vì còn lệnh file đang chờ ảnh này.".to_owned(),
        FeatureText::NotSavedTitle => "Chưa lưu được".to_owned(),
        FeatureText::PreviewOnly { files } => format!("Chỉ có bản xem trước: {files}"),
        FeatureText::RatingSwitch => "Xếp hạng, cờ và nhãn màu".to_owned(),
        FeatureText::LowResourceSwitch => "Tiết kiệm CPU và RAM".to_owned(),
        FeatureText::BasicModeSwitch => "Chế độ cơ bản".to_owned(),
        FeatureText::BasicModeBusy => "Hãy chờ việc đang chạy kết thúc rồi bật chế độ cơ bản.".to_owned(),
        FeatureText::JpegSwitch => "Ghi xếp hạng vào tệp JPEG (thay đổi chính tệp ảnh)".to_owned(),
        FeatureText::JpegSwitchNotSaved { detail } => format!("Chưa lưu được công tắc ghi vào tệp JPEG ({detail})."),
        FeatureText::SwitchNotSaved { detail } => format!("Chưa lưu được công tắc xếp hạng ({detail})."),
        FeatureText::RatingMenu => "Xếp hạng".to_owned(),
        FeatureText::NoRating => "Bỏ số sao".to_owned(),
        FeatureText::Stars(stars) => format!("{stars} sao"),
        FeatureText::Picked => "Chọn".to_owned(),
        FeatureText::Rejected => "Loại".to_owned(),
        FeatureText::Unflagged => "Bỏ cờ".to_owned(),
        FeatureText::Red => "Đỏ".to_owned(),
        FeatureText::Yellow => "Vàng".to_owned(),
        FeatureText::Green => "Xanh lá".to_owned(),
        FeatureText::Blue => "Xanh dương".to_owned(),
        FeatureText::NoLabel => "Bỏ nhãn màu".to_owned(),
        FeatureText::FilterDropped => "Không ảnh nào khớp bộ lọc nên đang hiện tất cả ảnh.".to_owned(),
        FeatureText::LibraryMenu => "Lọc và sắp xếp".to_owned(),
        FeatureText::Shown { shown, total } => format!("Đang hiện {shown}/{total}"),
        FeatureText::Reading { read, total } => format!("Đang đọc thông tin ảnh: {read}/{total}"),
        FeatureText::ReadValues => "Đọc thông tin ảnh".to_owned(),
        FeatureText::ClearFilter => "Bỏ lọc và sắp xếp".to_owned(),
        FeatureText::MoreValues { count } => format!("Còn {count} giá trị không liệt kê"),
        FeatureText::Camera => "Máy ảnh".to_owned(),
        FeatureText::Lens => "Ống kính".to_owned(),
        FeatureText::Iso => "Độ nhạy ISO".to_owned(),
        FeatureText::CaptureDate => "Ngày chụp".to_owned(),
        FeatureText::MissingExif => "Không có EXIF".to_owned(),
        FeatureText::Flag => "Cờ".to_owned(),
        FeatureText::ColourLabel => "Nhãn màu".to_owned(),
        FeatureText::Unrated => "Chưa xếp sao".to_owned(),
        FeatureText::NotFlagged => "Không gắn cờ".to_owned(),
        FeatureText::FlagNotRecorded => "Chưa ghi cờ".to_owned(),
        FeatureText::NotLabeled => "Không có nhãn".to_owned(),
        FeatureText::KeywordFacet => "Từ khoá".to_owned(),
        FeatureText::NoKeywords => "Chưa có từ khoá".to_owned(),
        FeatureText::SortMenu => "Sắp xếp theo".to_owned(),
        FeatureText::FolderOrder => "Thứ tự thư mục".to_owned(),
        FeatureText::FileName => "Tên tệp".to_owned(),
        FeatureText::Descending => "Giảm dần".to_owned(),
        FeatureText::CleanupShownOnly { shown, total } => {
            format!("Chỉ kiểm tra {shown}/{total} ảnh mà bộ lọc đang hiện.")
        }
        FeatureText::SurveyMarked { count } => format!("Đã đánh dấu để xem nhiều ảnh ({count}/4)."),
        FeatureText::SurveyUnmarked { count } => format!("Đã bỏ đánh dấu xem nhiều ảnh ({count}/4)."),
        FeatureText::SurveyMarksFull => "Đã đánh dấu đủ 4 ảnh.".to_owned(),
        FeatureText::SurveyNeedsTwo { mark_key: false } => {
            "Cần ít nhất 2 ảnh để xem nhiều ảnh: hãy chuyển đến ảnh còn có ảnh phía sau.".to_owned()
        }
        FeatureText::SurveyNeedsTwo { mark_key: true } => {
            "Cần ít nhất 2 ảnh để xem nhiều ảnh: đánh dấu bằng phím S, hoặc chuyển đến ảnh còn có ảnh phía sau."
                .to_owned()
        }
        FeatureText::EditValue { param, value } => {
            format!(
                "Chỉnh ảnh: {} {}",
                vietnamese_param(param),
                vietnamese_number(param, value)
            )
        }
        FeatureText::EditUnavailable { file, detail } => format!("Hiện không chỉnh được {file} ({detail})."),
        FeatureText::EditNotSaved { file, detail } => format!("Chưa lưu được chỉnh sửa của {file} ({detail})."),
        FeatureText::Collections => "Bộ sưu tập".to_owned(),
        FeatureText::QuickCollection => "Bộ sưu tập nhanh".to_owned(),
        FeatureText::AddOrRemove => "Thêm hoặc bỏ ảnh này".to_owned(),
        FeatureText::ShowOnly => "Chỉ hiện".to_owned(),
        FeatureText::NewCollection => "Bộ sưu tập mới…".to_owned(),
        FeatureText::NewCollectionTitle => "Bộ sưu tập mới".to_owned(),
        FeatureText::RenameCollection => "Đổi tên bộ sưu tập".to_owned(),
        FeatureText::DeleteCollection => "Xóa bộ sưu tập".to_owned(),
        FeatureText::CollectionNameLabel => "Tên:".to_owned(),
        FeatureText::DeleteCollectionQuestion { name } => {
            format!("Xóa bộ sưu tập \"{name}\"? Ảnh vẫn được giữ.")
        }
        FeatureText::CollectionExists { name } => format!("Đã có bộ sưu tập tên \"{name}\"."),
        FeatureText::CollectionGone { name } => format!("Không còn bộ sưu tập tên \"{name}\"."),
        FeatureText::CollectionAdded { name, file } => format!("Đã thêm {file} vào {name}."),
        FeatureText::CollectionRemoved { name, file } => format!("Đã bỏ {file} khỏi {name}."),
        FeatureText::CollectionsNotSaved { detail } => format!("Không lưu được bộ sưu tập: {detail}."),
        FeatureText::QuickEdit => "Chỉnh nhanh".to_owned(),
        FeatureText::EditPanelRow { param, value } => {
            format!("{} {}", vietnamese_param(param), vietnamese_number(param, value))
        }
        FeatureText::RawSwitch => "Phát triển từ dữ liệu cảm biến".to_owned(),
        FeatureText::RawRow { field, value } => {
            let name = match field {
                RawField::Exposure => "Phơi sáng cảm biến",
                RawField::Temperature => "Nhiệt độ màu cảm biến",
                RawField::Tint => "Sắc thái cảm biến",
                RawField::Recovery => "Khôi phục vùng sáng",
            };
            format!("{name} {}", vietnamese_number(raw_number_of(field), value))
        }
        FeatureText::RawCost => "Giải mã dữ liệu cảm biến của tệp RAW: mất vài giây và vài trăm MB bộ nhớ.".to_owned(),
        FeatureText::RawUnavailable { reason } => format!("Không dùng được: {reason}"),
        FeatureText::RawPairHint => "Muốn phát triển từ dữ liệu cảm biến, hãy mở ảnh RAW của cặp này.".to_owned(),
        FeatureText::LensDatabaseSwitch => "Chỉnh theo cơ sở dữ liệu ống kính".to_owned(),
        FeatureText::LensDatabaseName { name } => format!("Ống kính: {name}"),
        FeatureText::LensDatabaseLooking => "Đang tìm ống kính...".to_owned(),
        FeatureText::LensDatabaseRefused(reason) => match reason {
            LensRefusal::Unreadable => "Không đọc được ảnh.",
            LensRefusal::NotInstalled => "Chưa cài dữ liệu ống kính.",
            LensRefusal::NoCamera => "Không nhận ra máy ảnh của ảnh này.",
            LensRefusal::NoLensName => "Ảnh không ghi tên ống kính.",
            LensRefusal::UnknownLens => "Ống kính không có trong dữ liệu.",
            LensRefusal::Ambiguous => "Có nhiều ống kính khớp.",
            LensRefusal::OutsideFocal => "Dữ liệu không có tiêu cự này.",
            LensRefusal::NotRectilinear => "Không phải ống kính thẳng (rectilinear).",
            LensRefusal::SmallerSensor => "Ống kính chỉ được đo trên cảm biến nhỏ hơn.",
        }
        .to_owned(),
        FeatureText::LensDatabaseCameraCorrected => "Máy ảnh có thể đã chỉnh sẵn ảnh này.".to_owned(),
        FeatureText::LensDatabaseFileProfile => "Không dùng: đang bật hồ sơ ống kính trong tệp.".to_owned(),
        FeatureText::LensProfileSwitch => "Dùng hồ sơ ống kính trong tệp".to_owned(),
        FeatureText::LensProfileTip => {
            "Sửa méo và độ sáng góc theo mô tả trong tệp DNG, trước khi áp các thanh trượt.".to_owned()
        }
        FeatureText::LensProfileRefused(reason) => {
            let reason = match reason {
                ProfileRefusal::Unreadable => "không đọc được tệp",
                ProfileRefusal::Damaged => "dữ liệu bị hỏng",
                ProfileRefusal::TooLarge => "dữ liệu quá lớn",
                ProfileRefusal::Unsupported => "cần một phép sửa mà chương trình này không làm",
                ProfileRefusal::Tangential => "hồ sơ sửa cho ống kính bị lệch nghiêng",
                ProfileRefusal::OffCentre => "tâm không nằm giữa ảnh",
                ProfileRefusal::Size => "hồ sơ dành cho kích thước ảnh khác",
                ProfileRefusal::Values => "có giá trị không thể đúng",
            };
            format!("Không dùng hồ sơ ống kính: {reason}.")
        }
        FeatureText::RawDeveloping => "Đang phát triển từ dữ liệu cảm biến, tạm hiện ảnh xem trước…".to_owned(),
        FeatureText::RawReduced => "Đang hiện từ dữ liệu cảm biến thu nhỏ; khi xuất vẫn dùng đủ kích thước.".to_owned(),
        FeatureText::RawFailed { reason } => {
            format!("Chưa phát triển được từ dữ liệu cảm biến, đang hiện ảnh xem trước: {reason}")
        }
        FeatureText::RawNoiseLost => "ảnh khử nhiễu đã lưu bị mất, hỏng hoặc không khớp với ảnh này".to_owned(),
        FeatureText::RawNoiseRemake => "Ảnh khử nhiễu đã mất hoặc hỏng: bấm Tạo lại".to_owned(),
        FeatureText::EditModeEntry => "Chế độ chỉnh sửa".to_owned(),
        FeatureText::CopyEdit => "Sao chép thông số chỉnh".to_owned(),
        FeatureText::PasteEdit => "Dán thông số chỉnh".to_owned(),
        FeatureText::PasteLens => "Dán hiệu chỉnh ống kính".to_owned(),
        FeatureText::SavePreset => "Lưu thành mẫu…".to_owned(),
        FeatureText::SavePresetTitle => "Lưu mẫu".to_owned(),
        FeatureText::ApplyPreset => "Áp dụng mẫu".to_owned(),
        FeatureText::PresetNameLabel => "Tên mẫu:".to_owned(),
        FeatureText::ReplacePresetQuestion { name } => format!("Thay mẫu \"{name}\" đã có?"),
        FeatureText::EditCopied => "Đã sao chép thông số chỉnh.".to_owned(),
        FeatureText::PresetSaved { name } => format!("Đã lưu mẫu \"{name}\"."),
        FeatureText::PresetNotSaved { name, detail } => format!("Chưa lưu được mẫu \"{name}\" ({detail})."),
        FeatureText::PresetNameInvalid => "Tên mẫu cần từ 1 đến 64 ký tự.".to_owned(),
        FeatureText::PresetNameTaken => "tên này đã được dùng".to_owned(),
        FeatureText::PresetsNotRead { detail } => format!("Không đọc được danh sách mẫu ({detail})."),
        FeatureText::Export(text) => export_vietnamese(text),
    }
}

/// The sentence for a language code (`"vi"`, `"vi-VN"`, any case = Vietnamese; everything else English).
pub fn text_for(language_code: &str, text: FeatureText<'_>) -> String {
    if super::is_vietnamese(language_code) {
        vietnamese(text)
    } else {
        english(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn export_texts() -> [ExportText<'static>; 22] {
        [
            ExportText::Menu,
            ExportText::Run,
            ExportText::Cancel,
            ExportText::Quality,
            ExportText::LongestSide,
            ExportText::OriginalSize,
            ExportText::Reading { file: "F.cr3" },
            ExportText::Processing { file: "F.cr3" },
            ExportText::Writing { file: "F.cr3" },
            ExportText::Done {
                name: "F.jpg",
                width: 6000,
                height: 4000,
                size: "3 MB",
                preview_only: false,
            },
            ExportText::Done {
                name: "F.jpg",
                width: 1616,
                height: 1080,
                size: "1 MB",
                preview_only: true,
            },
            ExportText::Canceled,
            ExportText::Busy,
            ExportText::Closing,
            ExportText::Failed {
                file: "F.cr3",
                reason: "R.",
            },
            ExportText::EditUnreadable,
            ExportText::ReducedOnly,
            ExportText::SourcePath,
            ExportText::NoFreeName,
            ExportText::DecodeFailed { detail: "D" },
            ExportText::ProcessFailed { detail: "D" },
            ExportText::WriteFailed { detail: "D" },
        ]
    }

    /// Every sentence, with arguments that can be searched for.
    fn all() -> Vec<FeatureText<'static>> {
        let not_saved = |value| FeatureText::NotSaved {
            value,
            file: "F.cr3",
            reason: "R.",
        };
        vec![
            not_saved(ValueText::Rating),
            not_saved(ValueText::Flag),
            not_saved(ValueText::Label),
            not_saved(ValueText::Keywords),
            not_saved(ValueText::Info),
            FeatureText::Undone {
                value: ValueText::Rating,
                file: "F.cr3",
            },
            FeatureText::NotUndone {
                value: ValueText::Flag,
                file: "F.cr3",
                reason: "R.",
            },
            FeatureText::ChangedSince,
            FeatureText::OldValueUnknown,
            FeatureText::LoneJpeg,
            FeatureText::ReadOnlyFormat,
            FeatureText::SettingsNotUnderstood,
            FeatureText::SwitchedOff,
            FeatureText::SidecarOfAnotherImage,
            FeatureText::ReadOnlySidecar,
            FeatureText::PhotoMissing,
            FeatureText::AmbiguousSidecar,
            FeatureText::SidecarBusy,
            FeatureText::BadSidecar { detail: "D" },
            FeatureText::NoBackup { detail: "D" },
            FeatureText::Failed { detail: "D" },
            FeatureText::Stranded { kept: "K", detail: "D" },
            FeatureText::ActionNotRun,
            FeatureText::AdvanceHeld,
            FeatureText::NotSavedTitle,
            FeatureText::PreviewOnly { files: "F.cr3" },
            FeatureText::RatingSwitch,
            FeatureText::LowResourceSwitch,
            FeatureText::BasicModeSwitch,
            FeatureText::BasicModeBusy,
            FeatureText::SwitchNotSaved { detail: "D" },
            FeatureText::JpegSwitch,
            FeatureText::JpegSwitchNotSaved { detail: "D" },
            FeatureText::JpegSwitchedOff,
            FeatureText::JpegKept { detail: "D" },
            FeatureText::JpegReadOnly,
            FeatureText::JpegBusy,
            FeatureText::JpegNoBackup { detail: "D" },
            FeatureText::JpegStranded { kept: "K", detail: "D" },
            FeatureText::PartlySaved {
                value: ValueText::Rating,
                file: "F.cr3",
                saved: Place::Sidecar,
                reason: "R.",
            },
            FeatureText::PartlyUndone {
                value: ValueText::Flag,
                file: "F.cr3",
                saved: Place::Jpeg,
                reason: "R.",
            },
            FeatureText::RatingMenu,
            FeatureText::NoRating,
            FeatureText::Stars(1),
            FeatureText::Stars(5),
            FeatureText::Picked,
            FeatureText::Rejected,
            FeatureText::Unflagged,
            FeatureText::Red,
            FeatureText::Yellow,
            FeatureText::Green,
            FeatureText::Blue,
            FeatureText::NoLabel,
            FeatureText::FilterDropped,
            FeatureText::LibraryMenu,
            FeatureText::Shown { shown: 34, total: 500 },
            FeatureText::Reading { read: 34, total: 500 },
            FeatureText::ReadValues,
            FeatureText::ClearFilter,
            FeatureText::MoreValues { count: 34 },
            FeatureText::Camera,
            FeatureText::Lens,
            FeatureText::Iso,
            FeatureText::CaptureDate,
            FeatureText::MissingExif,
            FeatureText::Flag,
            FeatureText::ColourLabel,
            FeatureText::Unrated,
            FeatureText::NotFlagged,
            FeatureText::FlagNotRecorded,
            FeatureText::NotLabeled,
            FeatureText::KeywordFacet,
            FeatureText::NoKeywords,
            FeatureText::SortMenu,
            FeatureText::FolderOrder,
            FeatureText::FileName,
            FeatureText::Descending,
            FeatureText::CleanupShownOnly { shown: 34, total: 500 },
            FeatureText::SurveyMarked { count: 3 },
            FeatureText::SurveyUnmarked { count: 3 },
            FeatureText::SurveyMarksFull,
            FeatureText::SurveyNeedsTwo { mark_key: true },
            FeatureText::SurveyNeedsTwo { mark_key: false },
            FeatureText::EditValue {
                param: EditParam::Exposure,
                value: -5,
            },
            FeatureText::EditValue {
                param: EditParam::Contrast,
                value: 20,
            },
            FeatureText::EditUnavailable {
                file: "F.cr3",
                detail: "D",
            },
            FeatureText::EditNotSaved {
                file: "F.cr3",
                detail: "D",
            },
            FeatureText::Collections,
            FeatureText::QuickCollection,
            FeatureText::AddOrRemove,
            FeatureText::ShowOnly,
            FeatureText::NewCollection,
            FeatureText::NewCollectionTitle,
            FeatureText::RenameCollection,
            FeatureText::DeleteCollection,
            FeatureText::CollectionNameLabel,
            FeatureText::DeleteCollectionQuestion { name: "N" },
            FeatureText::CollectionExists { name: "N" },
            FeatureText::CollectionGone { name: "N" },
            FeatureText::CollectionAdded {
                name: "N",
                file: "F.cr3",
            },
            FeatureText::CollectionRemoved {
                name: "N",
                file: "F.cr3",
            },
            FeatureText::CollectionsNotSaved { detail: "D" },
            FeatureText::QuickEdit,
            FeatureText::RawSwitch,
            FeatureText::RawRow {
                field: RawField::Exposure,
                value: 50,
            },
            FeatureText::RawRow {
                field: RawField::Temperature,
                value: 20,
            },
            FeatureText::RawRow {
                field: RawField::Tint,
                value: -20,
            },
            FeatureText::RawRow {
                field: RawField::Recovery,
                value: 40,
            },
            FeatureText::RawCost,
            FeatureText::RawUnavailable { reason: "R." },
            FeatureText::RawPairHint,
            FeatureText::LensDatabaseSwitch,
            FeatureText::LensDatabaseName { name: "N" },
            FeatureText::LensDatabaseLooking,
            FeatureText::LensDatabaseRefused(LensRefusal::Unreadable),
            FeatureText::LensDatabaseRefused(LensRefusal::NotInstalled),
            FeatureText::LensDatabaseRefused(LensRefusal::NoCamera),
            FeatureText::LensDatabaseRefused(LensRefusal::NoLensName),
            FeatureText::LensDatabaseRefused(LensRefusal::UnknownLens),
            FeatureText::LensDatabaseRefused(LensRefusal::Ambiguous),
            FeatureText::LensDatabaseRefused(LensRefusal::OutsideFocal),
            FeatureText::LensDatabaseRefused(LensRefusal::NotRectilinear),
            FeatureText::LensDatabaseRefused(LensRefusal::SmallerSensor),
            FeatureText::LensDatabaseCameraCorrected,
            FeatureText::LensDatabaseFileProfile,
            FeatureText::LensProfileSwitch,
            FeatureText::LensProfileTip,
            FeatureText::LensProfileRefused(ProfileRefusal::Unreadable),
            FeatureText::LensProfileRefused(ProfileRefusal::Damaged),
            FeatureText::LensProfileRefused(ProfileRefusal::TooLarge),
            FeatureText::LensProfileRefused(ProfileRefusal::Unsupported),
            FeatureText::LensProfileRefused(ProfileRefusal::Tangential),
            FeatureText::LensProfileRefused(ProfileRefusal::OffCentre),
            FeatureText::LensProfileRefused(ProfileRefusal::Size),
            FeatureText::LensProfileRefused(ProfileRefusal::Values),
            FeatureText::RawDeveloping,
            FeatureText::RawReduced,
            FeatureText::RawFailed { reason: "R." },
            FeatureText::RawNoiseLost,
            FeatureText::RawNoiseRemake,
            FeatureText::EditPanelRow {
                param: EditParam::Exposure,
                value: -5,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Tint,
                value: 20,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Highlights,
                value: -40,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Shadows,
                value: 30,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Whites,
                value: 20,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Blacks,
                value: -10,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Vibrance,
                value: 50,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Saturation,
                value: -60,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Clarity,
                value: 45,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Texture,
                value: -25,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Dehaze,
                value: 55,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CurveLow,
                value: -15,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CurveMiddle,
                value: 25,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CurveHigh,
                value: 35,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CropRatio,
                value: 0,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CropSize,
                value: 900,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CropX,
                value: -50,
            },
            FeatureText::EditPanelRow {
                param: EditParam::CropY,
                value: 250,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Straighten,
                value: -120,
            },
            FeatureText::EditPanelRow {
                param: EditParam::Sharpen,
                value: 40,
            },
            FeatureText::EditPanelRow {
                param: EditParam::SharpenRadius,
                value: 5,
            },
            FeatureText::EditPanelRow {
                param: EditParam::SharpenThreshold,
                value: 10,
            },
            FeatureText::EditPanelRow {
                param: EditParam::NoiseLuminance,
                value: 20,
            },
            FeatureText::EditPanelRow {
                param: EditParam::NoiseColor,
                value: 25,
            },
            FeatureText::EditPanelRow {
                param: EditParam::VignetteAmount,
                value: -30,
            },
            FeatureText::EditPanelRow {
                param: EditParam::VignetteMidpoint,
                value: 15,
            },
            FeatureText::EditPanelRow {
                param: EditParam::VignetteFeather,
                value: -5,
            },
            FeatureText::EditModeEntry,
            FeatureText::CopyEdit,
            FeatureText::PasteEdit,
            FeatureText::PasteLens,
            FeatureText::SavePreset,
            FeatureText::SavePresetTitle,
            FeatureText::ApplyPreset,
            FeatureText::PresetNameLabel,
            FeatureText::ReplacePresetQuestion { name: "N" },
            FeatureText::EditCopied,
            FeatureText::PresetSaved { name: "N" },
            FeatureText::PresetNotSaved { name: "N", detail: "D" },
            FeatureText::PresetNameInvalid,
            FeatureText::PresetNameTaken,
            FeatureText::PresetsNotRead { detail: "D" },
        ]
        .into_iter()
        .chain(export_texts().map(FeatureText::Export))
        .chain(MixAxis::ALL.into_iter().flat_map(|axis| {
            MixBand::ALL.into_iter().map(move |band| FeatureText::EditPanelRow {
                param: EditParam::Mix(axis, band),
                value: 5,
            })
        }))
        .collect()
    }

    #[test]
    fn every_sentence_has_its_own_english_and_vietnamese_text_with_its_arguments() {
        let mut seen = std::collections::HashSet::new();
        for text in all() {
            let (en, vi) = (english(text), vietnamese(text));
            // `Failed` is only the message of the system, in its own language.
            if !matches!(text, FeatureText::Failed { .. }) {
                assert_ne!(en, vi, "{text:?}");
                assert!(seen.insert(en.clone()) && seen.insert(vi.clone()), "{text:?}");
            }
            for sentence in [en, vi] {
                match text {
                    FeatureText::Undone { file, .. } => assert!(sentence.contains(file), "{sentence}"),
                    FeatureText::NotSaved { file, reason, .. }
                    | FeatureText::NotUndone { file, reason, .. }
                    | FeatureText::PartlySaved { file, reason, .. }
                    | FeatureText::PartlyUndone { file, reason, .. } => {
                        assert!(sentence.contains(file) && sentence.ends_with(reason), "{sentence}");
                    }
                    FeatureText::BadSidecar { detail }
                    | FeatureText::SwitchNotSaved { detail }
                    | FeatureText::JpegSwitchNotSaved { detail }
                    | FeatureText::JpegKept { detail }
                    | FeatureText::JpegNoBackup { detail }
                    | FeatureText::NoBackup { detail }
                    | FeatureText::Failed { detail }
                    | FeatureText::CollectionsNotSaved { detail }
                    | FeatureText::PresetsNotRead { detail } => assert!(sentence.contains(detail), "{sentence}"),
                    FeatureText::DeleteCollectionQuestion { name }
                    | FeatureText::CollectionExists { name }
                    | FeatureText::CollectionGone { name }
                    | FeatureText::ReplacePresetQuestion { name }
                    | FeatureText::PresetSaved { name } => {
                        assert!(sentence.contains(name), "{sentence}");
                    }
                    FeatureText::PresetNotSaved { name, detail } => {
                        assert!(sentence.contains(name) && sentence.contains(detail), "{sentence}");
                    }
                    FeatureText::CollectionAdded { name, file } | FeatureText::CollectionRemoved { name, file } => {
                        assert!(sentence.contains(name) && sentence.contains(file), "{sentence}");
                    }
                    FeatureText::Stranded { kept, detail } | FeatureText::JpegStranded { kept, detail } => {
                        assert!(sentence.contains(kept) && sentence.contains(detail), "{sentence}");
                    }
                    FeatureText::PreviewOnly { files } => assert!(sentence.ends_with(files), "{sentence}"),
                    FeatureText::Export(
                        ExportText::Reading { file } | ExportText::Processing { file } | ExportText::Writing { file },
                    ) => assert!(sentence.contains(file), "{sentence}"),
                    FeatureText::Export(ExportText::Done {
                        name,
                        width,
                        height,
                        size,
                        ..
                    }) => {
                        for part in [name, &width.to_string(), &height.to_string(), size] {
                            assert!(sentence.contains(part), "{sentence}");
                        }
                    }
                    FeatureText::Export(ExportText::Failed { file, reason }) => {
                        assert!(sentence.contains(file) && sentence.ends_with(reason), "{sentence}");
                    }
                    FeatureText::Export(
                        ExportText::DecodeFailed { detail }
                        | ExportText::ProcessFailed { detail }
                        | ExportText::WriteFailed { detail },
                    ) => assert!(sentence.contains(&format!("({detail})")), "{sentence}"),
                    FeatureText::EditUnavailable { file, detail } | FeatureText::EditNotSaved { file, detail } => {
                        assert!(sentence.contains(file) && sentence.contains(detail), "{sentence}");
                    }
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn edit_values_carry_a_sign_and_exposure_two_decimals() {
        let value = |param, value| english(FeatureText::EditValue { param, value });
        assert_eq!(value(EditParam::Exposure, 0), "Edit: Exposure 0.00");
        assert_eq!(value(EditParam::Exposure, -5), "Edit: Exposure -0.05");
        assert_eq!(value(EditParam::Exposure, 150), "Edit: Exposure +1.50");
        assert_eq!(value(EditParam::Tint, 20), "Edit: Tint +20");
        assert_eq!(value(EditParam::Temperature, -100), "Edit: Temperature -100");
        assert_eq!(value(EditParam::Highlights, -40), "Edit: Highlights -40");
        assert_eq!(value(EditParam::Saturation, 0), "Edit: Saturation 0");
        assert_eq!(value(EditParam::Clarity, 20), "Edit: Local contrast +20");
        assert_eq!(value(EditParam::Texture, -20), "Edit: Surface detail -20");
        assert_eq!(value(EditParam::Dehaze, 30), "Edit: Haze removal +30");
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Texture,
                value: 10
            }),
            "Chỉnh ảnh: Chi tiết bề mặt +10"
        );
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Dehaze,
                value: -10
            }),
            "Chỉnh ảnh: Khử mù -10"
        );
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Clarity,
                value: -5
            }),
            "Chỉnh ảnh: Tương phản cục bộ -5"
        );
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Saturation,
                value: 5
            }),
            "Chỉnh ảnh: Độ bão hoà +5"
        );
        assert_eq!(value(EditParam::CropRatio, 0), "Edit: Crop ratio Original");
        assert_eq!(value(EditParam::CropRatio, 6), "Edit: Crop ratio 3:2");
        assert_eq!(value(EditParam::CropRatio, -1), "Edit: Crop ratio Custom");
        assert_eq!(value(EditParam::CropSize, 1000), "Edit: Crop size 100.0%");
        assert_eq!(value(EditParam::CropSize, 5), "Edit: Crop size 0.5%");
        assert_eq!(value(EditParam::CropX, -250), "Edit: Crop left-right -250");
        assert_eq!(value(EditParam::Straighten, 120), "Edit: Straighten +1.20°");
        assert_eq!(value(EditParam::Straighten, -5), "Edit: Straighten -0.05°");
        assert_eq!(value(EditParam::Straighten, 0), "Edit: Straighten 0.00°");
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Straighten,
                value: -1500
            }),
            "Chỉnh ảnh: Chỉnh thẳng -15.00°"
        );
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::CropRatio,
                value: 0
            }),
            "Chỉnh ảnh: Tỷ lệ cắt Gốc"
        );
    }

    #[test]
    fn detail_colour_mix_and_vignette_values_have_their_own_form() {
        let value = |param, value| english(FeatureText::EditValue { param, value });
        let red_hue = EditParam::Mix(MixAxis::Hue, MixBand::Red);
        assert_eq!(value(red_hue, 5), "Edit: Red hue +5");
        assert_eq!(
            value(EditParam::Mix(MixAxis::Luminance, MixBand::Magenta), -20),
            "Edit: Magenta luminance -20"
        );
        assert_eq!(value(EditParam::VignetteAmount, 0), "Edit: Vignette 0");
        assert_eq!(value(EditParam::Sharpen, 40), "Edit: Sharpening 40");
        // A mask takes from the value of the whole photo.
        assert_eq!(value(EditParam::Sharpen, -40), "Edit: Sharpening -40");
        assert_eq!(value(EditParam::NoiseLuminance, -5), "Edit: Noise reduction -5");
        assert_eq!(value(EditParam::NoiseColor, 25), "Edit: Colour noise reduction 25");
        assert_eq!(value(EditParam::SharpenRadius, -5), "Edit: Sharpening radius 0.5 px");
        assert_eq!(value(EditParam::SharpenRadius, 0), "Edit: Sharpening radius 1.0 px");
        assert_eq!(value(EditParam::SharpenRadius, 20), "Edit: Sharpening radius 3.0 px");
        assert_eq!(
            vietnamese(FeatureText::EditValue {
                param: EditParam::Mix(MixAxis::Saturation, MixBand::Aqua),
                value: -5
            }),
            "Chỉnh ảnh: Bão hoà xanh lơ -5"
        );
    }

    #[test]
    fn every_detail_colour_mix_and_vignette_value_has_its_own_name() {
        let expected = [
            ("Red hue", "Tông màu đỏ"),
            ("Orange hue", "Tông màu cam"),
            ("Yellow hue", "Tông màu vàng"),
            ("Green hue", "Tông màu xanh lá"),
            ("Aqua hue", "Tông màu xanh lơ"),
            ("Blue hue", "Tông màu xanh dương"),
            ("Purple hue", "Tông màu tím"),
            ("Magenta hue", "Tông màu hồng sen"),
            ("Red saturation", "Bão hoà đỏ"),
            ("Orange saturation", "Bão hoà cam"),
            ("Yellow saturation", "Bão hoà vàng"),
            ("Green saturation", "Bão hoà xanh lá"),
            ("Aqua saturation", "Bão hoà xanh lơ"),
            ("Blue saturation", "Bão hoà xanh dương"),
            ("Purple saturation", "Bão hoà tím"),
            ("Magenta saturation", "Bão hoà hồng sen"),
            ("Red luminance", "Độ sáng đỏ"),
            ("Orange luminance", "Độ sáng cam"),
            ("Yellow luminance", "Độ sáng vàng"),
            ("Green luminance", "Độ sáng xanh lá"),
            ("Aqua luminance", "Độ sáng xanh lơ"),
            ("Blue luminance", "Độ sáng xanh dương"),
            ("Purple luminance", "Độ sáng tím"),
            ("Magenta luminance", "Độ sáng hồng sen"),
            ("Sharpening", "Làm nét"),
            ("Sharpening radius", "Bán kính làm nét"),
            ("Sharpening threshold", "Ngưỡng làm nét"),
            ("Noise reduction", "Khử nhiễu độ sáng"),
            ("Colour noise reduction", "Khử nhiễu màu"),
            ("Vignette", "Tối góc"),
            ("Vignette midpoint", "Điểm giữa tối góc"),
            ("Vignette softness", "Độ mềm tối góc"),
            ("Distortion", "Méo hình"),
            ("Red/cyan edges", "Viền đỏ/lục lam"),
            ("Blue/yellow edges", "Viền xanh dương/vàng"),
            ("Corner brightness", "Độ sáng góc"),
            ("Midpoint", "Điểm giữa"),
            ("Purple fringe", "Viền tím"),
        ];
        let mix = MixAxis::ALL
            .into_iter()
            .flat_map(|axis| MixBand::ALL.into_iter().map(move |band| EditParam::Mix(axis, band)));
        let params: Vec<EditParam> = mix
            .chain([
                EditParam::Sharpen,
                EditParam::SharpenRadius,
                EditParam::SharpenThreshold,
                EditParam::NoiseLuminance,
                EditParam::NoiseColor,
                EditParam::VignetteAmount,
                EditParam::VignetteMidpoint,
                EditParam::VignetteFeather,
                EditParam::Distortion,
                EditParam::RedFringe,
                EditParam::BlueFringe,
                EditParam::CornerLight,
                EditParam::CornerMidpoint,
                EditParam::Defringe,
            ])
            .collect();
        assert_eq!(params.len(), expected.len());
        for (param, (english_name, vietnamese_name)) in params.into_iter().zip(expected) {
            assert_eq!(english_param(param), english_name, "{param:?}");
            assert_eq!(vietnamese_param(param), vietnamese_name, "{param:?}");
        }
    }

    #[test]
    fn vietnamese_is_picked_by_the_primary_language_code() {
        for code in ["vi", "VI-vn", " vi_VN "] {
            assert_eq!(
                text_for(code, FeatureText::PhotoMissing),
                vietnamese(FeatureText::PhotoMissing)
            );
        }
        for code in ["en", "de", "", "vie"] {
            assert_eq!(
                text_for(code, FeatureText::PhotoMissing),
                english(FeatureText::PhotoMissing)
            );
        }
    }
}
