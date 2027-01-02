//! Rust-only, no C# counterpart: the texts of culling and of the keyboard (auto-advance, what the last key did, key
//! hints, the list of the keys and the command menus), in English and Vietnamese.

use super::{fixed, pick_with as pick};
use crate::input::feature_keys::FeatureKey;
use crate::input::review_command::{ReviewCommand, ReviewCommandType};
use crate::presenters::settings::shortcuts::FixedFeature;

pub fn auto_advance(code: &str) -> String {
    fixed(code, "Auto-advance after rating", "Tự chuyển ảnh sau khi đánh giá")
}

/// The mark on the rating badge while auto-advance is on.
pub fn auto_advance_badge(code: &str) -> String {
    fixed(code, "» Auto-advance", "» Tự chuyển ảnh")
}

pub fn auto_advance_not_saved(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The auto-advance switch was not saved ({detail})."),
        || format!("Chưa lưu được công tắc tự chuyển ảnh ({detail})."),
    )
}

/// A rating key was pressed while rating is off.
pub fn rating_off(code: &str) -> String {
    fixed(
        code,
        "Rating is off. Turn on Rating in the Tools menu to use these keys.",
        "Tính năng đánh giá đang tắt. Bật trong menu Công cụ để dùng các phím này.",
    )
}

pub fn first_photo(code: &str) -> String {
    fixed(code, "First photo.", "Đây là ảnh đầu tiên.")
}

/// `next_folder`: the key of the next folder, `None` when it has none.
pub fn last_photo(code: &str, next_folder: Option<&str>) -> String {
    match next_folder {
        Some(key) => pick(
            code,
            || format!("Last photo. {key}: next folder."),
            || format!("Đã đến ảnh cuối. {key}: thư mục kế tiếp."),
        ),
        None => fixed(code, "Last photo.", "Đã đến ảnh cuối."),
    }
}

/// `text`, followed by the way back when there is a key for it.
fn with_undo_hint(code: &str, text: String, undo: Option<&str>) -> String {
    match undo {
        Some(key) => pick(
            code,
            || format!("{text} ({key} to undo)"),
            || format!("{text} ({key} để hoàn tác)"),
        ),
        None => text,
    }
}

pub fn moved(code: &str, file: &str, folder: &str, undo: Option<&str>) -> String {
    let text = pick(
        code,
        || format!("Moved {file} to {folder}"),
        || format!("Đã chuyển {file} đến {folder}"),
    );
    with_undo_hint(code, text, undo)
}

pub fn recycled(code: &str, file: &str, undo: Option<&str>) -> String {
    let text = pick(
        code,
        || format!("{file} is in the Recycle Bin"),
        || format!("{file} đã vào Thùng rác"),
    );
    with_undo_hint(code, text, undo)
}

/// Some files of a capture could not go to the Recycle Bin.
pub fn deleted_permanently(code: &str, files: &str) -> String {
    pick(
        code,
        || format!("Deleted permanently: {files}"),
        || format!("Đã xóa vĩnh viễn: {files}"),
    )
}

/// Ctrl+Z in the Classic quick edit with no step left: it never goes on to the file undo.
pub fn nothing_to_undo_classic(code: &str) -> String {
    fixed(
        code,
        "Nothing left to undo in this edit. To undo a file operation, press E, then Ctrl+Z.",
        "Không còn bước chỉnh sửa để hoàn tác. Muốn hoàn tác thao tác tệp, nhấn E rồi Ctrl+Z.",
    )
}

pub fn before_after(code: &str) -> String {
    fixed(code, "Show before", "Xem ảnh trước khi sửa")
}

/// `text` followed by its key.
pub fn with_key(text: &str, key: &str) -> String {
    format!("{text} ({key})")
}

/// The hover text of the Fit button, naming the key that fits now.
pub fn fit_tool_tip(code: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => pick(
            code,
            || format!("Click Fit, press {key}, or double-click the image to fit it to the window"),
            || format!("Nhấn Fit, phím {key} hoặc nhấp đúp vào ảnh để vừa cửa sổ"),
        ),
        None => fixed(
            code,
            "Click Fit or double-click the image to fit it to the window",
            "Nhấn Fit hoặc nhấp đúp vào ảnh để vừa cửa sổ",
        ),
    }
}

pub fn top_bar(code: &str) -> String {
    fixed(code, "Show or hide the top bar", "Ẩn/hiện thanh trên")
}

pub fn left_panel(code: &str) -> String {
    fixed(code, "Show or hide the left panel", "Ẩn/hiện bảng bên trái")
}

pub fn right_panel(code: &str) -> String {
    fixed(code, "Show or hide the right panel", "Ẩn/hiện bảng bên phải")
}

pub fn file_menu(code: &str) -> String {
    fixed(code, "File actions", "Thao tác tệp")
}

pub fn view_menu(code: &str) -> String {
    fixed(code, "View", "Xem")
}

pub fn move_to(code: &str) -> String {
    fixed(code, "Move to…", "Chuyển đến…")
}

pub fn copy_to(code: &str) -> String {
    fixed(code, "Copy to…", "Sao chép đến…")
}

pub fn compare(code: &str) -> String {
    fixed(code, "Compare", "So sánh")
}

pub fn survey_mark(code: &str) -> String {
    fixed(
        code,
        "Mark or unmark for survey",
        "Đánh dấu hoặc bỏ dấu để xem nhiều ảnh",
    )
}

pub fn survey(code: &str) -> String {
    fixed(code, "Survey", "Xem nhiều ảnh")
}

pub fn fullscreen(code: &str) -> String {
    fixed(code, "Full screen", "Toàn màn hình")
}

pub fn info_overlay(code: &str) -> String {
    fixed(code, "Photo information", "Thông tin ảnh")
}

pub fn keep_zoom(code: &str) -> String {
    fixed(code, "Keep zoom", "Giữ mức phóng")
}

pub fn shortcuts_title(code: &str) -> String {
    fixed(code, "Keyboard shortcuts", "Phím tắt")
}

/// The groups of the list of keys, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum HelpGroup {
    Browse,
    Zoom,
    Files,
    Rate,
    Develop,
    Other,
}

impl HelpGroup {
    pub fn title(self, code: &str) -> String {
        let (english, vietnamese) = match self {
            Self::Browse => ("Browse", "Duyệt"),
            Self::Zoom => ("Zoom and view", "Thu phóng và xem"),
            Self::Files => ("Files", "Tệp"),
            Self::Rate => ("Rating", "Đánh giá"),
            Self::Develop => ("Edit", "Chỉnh sửa"),
            Self::Other => ("Other", "Khác"),
        };
        fixed(code, english, vietnamese)
    }
}

/// What the Shift variants of the keys do, below the list.
pub fn shift_note(code: &str) -> String {
    fixed(
        code,
        "Shift with a rating key: go to the next photo (with auto-advance on: stay). Shift with Move or Copy: choose the folder.",
        "Shift kèm phím đánh giá: chuyển sang ảnh kế (khi đang tự chuyển ảnh: ở lại). Shift kèm Chuyển hoặc Sao chép: chọn thư mục.",
    )
}

/// What a key does, for the list of the keys; `None` for what is not listed: a command that only refuses or says
/// something, closing the window, and a profile action (it is listed with its own name).
pub fn help_label(command: ReviewCommand, code: &str) -> Option<(HelpGroup, String)> {
    use HelpGroup as G;
    use ReviewCommandType as C;
    let (group, english, vietnamese) = match command.kind {
        C::Next | C::SurveyNext => (G::Browse, "Next", "Ảnh kế"),
        C::Previous | C::SurveyPrevious => (G::Browse, "Previous", "Ảnh trước"),
        C::Skip => (G::Browse, "Skip", "Bỏ qua"),
        C::FirstImage => (G::Browse, "First photo", "Ảnh đầu"),
        C::LastImage => (G::Browse, "Last photo", "Ảnh cuối"),
        C::NextFolder => (G::Browse, "Next folder", "Thư mục kế tiếp"),
        C::PreviousFolder => (G::Browse, "Previous folder", "Thư mục trước"),
        C::OpenFolder => (G::Browse, "Open folder", "Mở thư mục"),
        C::Refresh => (G::Browse, "Refresh", "Làm mới"),
        C::GridMove => (G::Browse, "Move in the grid", "Di chuyển trong lưới"),
        C::ShowGrid => (G::Browse, "Grid", "Lưới"),
        C::ShowLoupe => (G::Browse, "One photo", "Một ảnh"),
        C::SelectAll => (G::Browse, "Select all", "Chọn tất cả"),
        C::ToggleFilterBar => (G::Browse, "Filter bar", "Thanh lọc"),
        C::ToggleFit => (G::Zoom, "Fit", "Vừa cửa sổ"),
        C::ZoomIn => (G::Zoom, "Zoom in", "Phóng to"),
        C::ZoomOut => (G::Zoom, "Zoom out", "Thu nhỏ"),
        C::ZoomActualSize => (G::Zoom, "100 %", "100 %"),
        C::ClickZoom | C::ZoomToggleActual => (G::Zoom, "Zoom at the pointer", "Phóng tại con trỏ"),
        C::CustomZoom => (G::Zoom, "Choose the zoom", "Chọn mức phóng"),
        C::FitWidth | C::FitWidth2 => (G::Zoom, "Fit the width", "Vừa chiều ngang"),
        C::FitHeight => (G::Zoom, "Fit the height", "Vừa chiều dọc"),
        C::ToggleKeepZoom => (G::Zoom, "Keep zoom", "Giữ mức phóng"),
        C::CellSize => (G::Zoom, "Thumbnail size", "Cỡ ảnh thu nhỏ"),
        C::Fullscreen | C::ExitFullscreen => (G::Zoom, "Full screen", "Toàn màn hình"),
        C::ToggleInfoOverlay => (G::Zoom, "Photo information", "Thông tin ảnh"),
        C::ToggleCompare | C::TwoPhotoView => (G::Zoom, "Compare", "So sánh"),
        C::ToggleCaptureMember => (G::Zoom, "JPEG or RAW", "JPEG hoặc RAW"),
        C::TogglePanels => (G::Zoom, "Panels", "Bảng bên"),
        C::MarkForSurvey => (G::Zoom, "Mark for the survey", "Đánh dấu để so nhiều ảnh"),
        C::ToggleSurvey => (G::Zoom, "Survey", "So nhiều ảnh"),
        C::SurveyDrop => (G::Zoom, "Take out of the survey", "Bỏ khỏi so nhiều ảnh"),
        C::Undo => (G::Files, "Undo", "Hoàn tác"),
        C::Recycle => (G::Files, "Recycle Bin", "Vào Thùng rác"),
        C::MoveToFolder => (G::Files, "Move to…", "Chuyển đến…"),
        C::CopyToFolder => (G::Files, "Copy to…", "Sao chép đến…"),
        C::RenameFile => (G::Files, "Rename", "Đổi tên"),
        C::OpenInDefaultEditor => (G::Files, "Open in the editor", "Mở bằng trình sửa ảnh"),
        C::ExportJpeg => (G::Files, "Export", "Xuất ảnh"),
        C::ToggleQuickCollection => (G::Files, "Quick collection", "Bộ sưu tập nhanh"),
        C::SetRating => {
            // The hint of a switched-off rating changes nothing.
            let stars = u8::try_from(command.action_index).ok()?;
            return Some((G::Rate, format!("{stars}★")));
        }
        C::SetFlag => match command.action_index {
            1 => (G::Rate, "Pick", "Chọn"),
            -1 => (G::Rate, "Reject", "Loại"),
            _ => (G::Rate, "No flag", "Bỏ cờ"),
        },
        C::SetLabel => match command.action_index {
            0 => (G::Rate, "Red label", "Nhãn đỏ"),
            1 => (G::Rate, "Yellow label", "Nhãn vàng"),
            2 => (G::Rate, "Green label", "Nhãn xanh lá"),
            _ => (G::Rate, "Blue label", "Nhãn xanh dương"),
        },
        C::AddKeywords => (G::Rate, "Add keywords", "Thêm từ khoá"),
        C::ApplyMetadataTemplate => (G::Rate, "Apply the template", "Áp mẫu thông tin"),
        C::ToggleEdit => (G::Develop, "Edit mode", "Chế độ chỉnh sửa"),
        C::ShowDevelop => (G::Develop, "Develop", "Chỉnh sửa"),
        C::EditSelect => (
            G::Develop,
            "Choose a value (Shift: group)",
            "Chọn thông số (Shift: nhóm)",
        ),
        C::EditAdjust => (
            G::Develop,
            "Change the value (Shift: large step)",
            "Tăng giảm thông số (Shift: bước lớn)",
        ),
        C::EditReset => (G::Develop, "Reset (Shift: all)", "Đặt lại (Shift: tất cả)"),
        C::EditTurn => (G::Develop, "Turn", "Xoay"),
        C::EditUndo => (G::Develop, "Undo the edit step", "Hoàn tác bước chỉnh"),
        C::EditRedo => (G::Develop, "Redo the edit step", "Làm lại bước chỉnh"),
        C::CopyEdits => (G::Develop, "Copy the edit", "Sao chép chỉnh sửa"),
        C::PasteEdits => (G::Develop, "Paste the edit", "Dán chỉnh sửa"),
        C::AutoTone => (G::Develop, "Auto", "Tự động"),
        C::ToggleBeforeAfter => (G::Develop, "Before / after", "Trước / sau"),
        C::ToggleCrop => (G::Develop, "Crop", "Cắt ảnh"),
        C::ToggleSpot => (G::Develop, "Spot removal", "Xóa vết"),
        C::CurveDelete => (G::Develop, "Delete the curve point", "Xóa điểm đường cong"),
        C::MaskKey => match command.action_index {
            0 => (G::Develop, "Delete the mask", "Xóa mặt nạ"),
            1 => (G::Develop, "Show the mask", "Hiện mặt nạ"),
            3 | 4 => (G::Develop, "Brush size", "Cỡ cọ"),
            5 => (G::Develop, "Erase with the brush", "Tẩy bằng cọ"),
            _ => return None,
        },
        C::GuideKey => match command.action_index {
            0 => (G::Develop, "Delete the guide line", "Xóa đường dẫn"),
            1 => (G::Develop, "Done", "Xong"),
            _ => return None,
        },
        C::WorkspaceEscape => (G::Other, "Back", "Quay lại"),
        C::Feature => {
            let (english, vietnamese) = match command.feature_key()? {
                FeatureKey::SecondToggle => ("Second screen", "Màn hình phụ"),
                FeatureKey::SecondMode => ("Mode of the second screen", "Chế độ màn hình phụ"),
                FeatureKey::SecondLock => ("Lock the second screen", "Khóa màn hình phụ"),
                FeatureKey::StackGroup => ("Group into a stack", "Gộp thành chồng"),
                FeatureKey::StackUngroup => ("Ungroup the stack", "Tách chồng"),
                FeatureKey::StackToggle => ("Open or close the stack", "Mở hoặc đóng chồng"),
                FeatureKey::StackTop => ("Put on top of the stack", "Đưa lên đầu chồng"),
                FeatureKey::SlidePause => ("Pause the slideshow", "Tạm dừng trình chiếu"),
                FeatureKey::SlideStop => ("Stop the slideshow", "Dừng trình chiếu"),
                FeatureKey::VideoPlay => ("Play or pause the video", "Phát hoặc dừng video"),
                FeatureKey::VideoBack => ("Video back", "Tua lùi video"),
                FeatureKey::VideoForward => ("Video forward", "Tua tới video"),
                FeatureKey::VideoMute => ("Mute the video", "Tắt tiếng video"),
                FeatureKey::PickFilter => (
                    "Show only the picks, or all again",
                    "Chỉ hiện ảnh Pick, hoặc hiện lại tất cả",
                ),
            };
            (G::Other, english, vietnamese)
        }
        C::AppKey => match command.action_index {
            0 => (G::Other, "This list", "Danh sách này"),
            _ => (G::Other, "Settings", "Cài đặt"),
        },
        C::Close => return None,
        C::RunAction => return None,
    };
    Some((group, fixed(code, english, vietnamese)))
}

/// The name of a built-in feature that a bound key turns off.
pub fn fixed_feature(code: &str, feature: FixedFeature) -> String {
    use FixedFeature as F;
    let (english, vietnamese) = match feature {
        F::Rating => ("rating", "đánh giá"),
        F::QuickCollection => ("Quick Collection", "bộ sưu tập nhanh"),
        F::Grid => ("grid view", "xem lưới"),
        F::Loupe => ("loupe view", "xem một ảnh"),
        F::Develop => ("Develop", "chỉnh sửa ảnh"),
        F::Survey => ("survey", "xem nhiều ảnh"),
        F::SurveyMark => ("survey mark", "đánh dấu xem nhiều ảnh"),
        F::SurveyDrop => ("take out of the survey", "bỏ khỏi xem nhiều ảnh"),
        F::SelectAll => ("select all (Ctrl+A)", "chọn tất cả (Ctrl+A)"),
        F::PasteSelection => (
            "paste onto the selection (Ctrl+Shift+V)",
            "dán lên các ảnh đã chọn (Ctrl+Shift+V)",
        ),
        F::TopBar => ("show or hide the top bar", "ẩn/hiện thanh trên"),
        F::FilmStrip => ("show or hide the filmstrip", "ẩn/hiện dải ảnh"),
        F::LeftPanel => ("show or hide the left panel", "ẩn/hiện bảng bên trái"),
        F::RightPanel => ("show or hide the right panel", "ẩn/hiện bảng bên phải"),
        F::KeyList => ("list of the keys", "danh sách phím tắt"),
        F::SecondScreen => ("second screen", "màn hình thứ hai"),
        F::VideoBackAndSettings => ("video back, Settings (Ctrl+,)", "tua lùi video, Cài đặt (Ctrl+,)"),
        F::VideoForward => ("video forward", "tua tới video"),
        F::VideoMute => ("video mute", "tắt tiếng video"),
        F::BeforeAfter => ("before / after", "trước / sau"),
        F::SpotTool => ("spot tool", "công cụ xóa vết"),
        F::ValueStep => ("change the edit value", "chỉnh giá trị đang chọn"),
        F::ValueChoice => ("choose the edit value", "chọn giá trị cần chỉnh"),
        F::PickFilter => ("show picked only (Ctrl+L)", "chỉ hiện ảnh Pick (Ctrl+L)"),
        F::Crop => ("crop", "cắt ảnh"),
        F::ZoomToggle => ("zoom 1:1", "thu phóng 1:1"),
        F::MaskOverlay => ("mask overlay", "lớp phủ mặt nạ"),
        F::EditRedo => ("redo the edit (Ctrl+Y)", "làm lại chỉnh sửa (Ctrl+Y)"),
        F::PlayPause => ("play or pause", "phát hoặc tạm dừng"),
    };
    fixed(code, english, vietnamese)
}

/// `list`: "key (feature), ...".
pub fn shadowed_keys(code: &str, list: &str) -> String {
    pick(
        code,
        || format!("Note: keys you bound turn built-in features off: {list}."),
        || format!("Lưu ý: phím bạn gán làm tắt tính năng có sẵn: {list}."),
    )
}
