//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`): the texts of the export formats and presets, in English and Vietnamese.

use super::fixed as pick;
use pr_core::edit::export_format::ExportFormat;

use crate::coordinators::export::{ExportNote, Upscale};

/// The name of the submenu of the formats.
pub fn format_menu(code: &str) -> String {
    pick(code, "Format", "Định dạng")
}

/// The entry of `format`; the same in every language.
pub const fn format_name(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Jpeg => "JPEG",
        ExportFormat::Png8 => "PNG 8 bit",
        ExportFormat::Png16 => "PNG 16 bit",
        ExportFormat::Tiff8 => "TIFF 8 bit",
        ExportFormat::Tiff16 => "TIFF 16 bit",
        ExportFormat::Dng => "DNG (linear, 16 bit)",
        ExportFormat::JpegHdr => "JPEG HDR (gain map)",
    }
}

/// The kind of file, as a sentence names it.
pub const fn file_kind(format: ExportFormat) -> &'static str {
    match format {
        ExportFormat::Jpeg | ExportFormat::JpegHdr => "JPEG",
        ExportFormat::Png8 | ExportFormat::Png16 => "PNG",
        ExportFormat::Tiff8 | ExportFormat::Tiff16 => "TIFF",
        ExportFormat::Dng => "DNG",
    }
}

/// The line under the formats while 16 bit is chosen.
pub fn sixteen_note(code: &str) -> String {
    pick(
        code,
        "True 16 bit only for a RAW developed from sensor data with sensor values, crop and quarter turns; otherwise \
         8-bit levels in a larger file.",
        "16 bit thật chỉ khi RAW phát triển từ cảm biến và chỉ dùng thông số cảm biến, crop, xoay 90 độ; còn lại là \
         mức 8 bit trong file lớn hơn.",
    )
}

/// [`sixteen_note`] for the menu, which is as wide as its longest entry.
pub fn sixteen_menu_note(code: &str) -> String {
    pick(
        code,
        "16 bit is real only for a RAW with sensor values",
        "16 bit chỉ thật với RAW dùng thông số cảm biến",
    )
}

/// What the status of a finished export in a 16-bit format adds; `deep`: the file holds samples of 16 bits.
pub fn depth_done(code: &str, deep: bool) -> String {
    if deep {
        pick(code, "Saved in 16 bit.", "Đã lưu 16 bit.")
    } else {
        pick(code, "Saved with 8-bit levels.", "Đã lưu với mức 8 bit.")
    }
}

/// The entry that exports while DNG is chosen.
pub fn run_dng(code: &str) -> String {
    pick(code, "Export as DNG", "Xuất thành DNG")
}

/// Why an export to a chosen folder made no file.
pub fn folder_unavailable(code: &str, folder: &str) -> String {
    pick(
        code,
        &format!("The target folder {folder} is not available; nothing was exported there or anywhere else"),
        &format!("Không dùng được thư mục đích {folder}; chưa xuất ảnh vào đâu cả"),
    )
}

/// Why an export with a file name pattern made no file.
pub fn name_pattern_unusable(code: &str) -> String {
    pick(
        code,
        "The file name pattern cannot make a file name; check the export options",
        "Mẫu tên file không tạo được tên; hãy xem lại tuỳ chọn xuất",
    )
}

/// `done`, the line of a finished export, with the chosen folder its file went to.
pub fn done_in(code: &str, done: String, folder: &str) -> String {
    let export = pick(code, "to the Export folder", "vào thư mục Export");
    let chosen = pick(
        code,
        &format!("to the folder {folder}"),
        &format!("vào thư mục {folder}"),
    );
    done.replacen(&export, &chosen, 1)
}

/// Why a photo that is not a RAW gave no DNG.
pub fn needs_raw(code: &str) -> String {
    pick(
        code,
        "A DNG needs a RAW photo; choose another format",
        "DNG cần ảnh RAW; hãy chọn định dạng khác",
    )
}

/// What the status of a finished DNG export adds: what the file is, and what of the export it does not hold.
pub fn dng_done(code: &str, notes: &[ExportNote]) -> String {
    let mut text = pick(
        code,
        "A linear DNG, not a copy of the original RAW mosaic.",
        "DNG tuyến tính, không phải bản sao dữ liệu mosaic của RAW gốc.",
    );
    if !notes.is_empty() {
        let names: Vec<String> = notes.iter().map(|&note| note_name(code, note)).collect();
        let names = names.join(", ");
        text.push(' ');
        text.push_str(&pick(
            code,
            &format!("Not in the DNG: {names}."),
            &format!("DNG không chứa: {names}."),
        ));
    }
    text
}

fn note_name(code: &str, note: ExportNote) -> String {
    let (english, vietnamese) = match note {
        ExportNote::Tone => ("tone", "ánh sáng"),
        ExportNote::Colour => ("colour", "màu"),
        ExportNote::Detail => ("detail and noise reduction", "chi tiết và khử nhiễu"),
        ExportNote::Masks => ("masks", "mặt nạ"),
        ExportNote::Spots => ("spot removal", "xóa đốm"),
        ExportNote::Removal => ("removed objects", "vật thể đã xóa"),
        ExportNote::Geometry => ("straighten and perspective", "chỉnh nghiêng và phối cảnh"),
        ExportNote::Lens => ("lens corrections", "hiệu chỉnh ống kính"),
        ExportNote::Vignette => ("vignette", "tối góc"),
        ExportNote::Grain => ("grain", "hạt film"),
        ExportNote::Crop => ("crop", "cắt ảnh"),
        ExportNote::Size => ("longest side", "giới hạn cạnh dài"),
        ExportNote::Watermark => ("watermark", "watermark"),
        ExportNote::NoHighlights => ("HDR highlights", "vùng sáng HDR"),
        ExportNote::CameraProfile => ("camera profile", "hồ sơ máy ảnh"),
        ExportNote::Sharpening => ("output sharpening", "làm nét đầu ra"),
    };
    pick(code, english, vietnamese)
}

/// The entry that exports while JPEG HDR is chosen.
pub fn run_jpeg_hdr(code: &str) -> String {
    pick(code, "Export as JPEG HDR", "Xuất thành JPEG HDR")
}

/// Why a photo that is not developed from sensor data gave no HDR JPEG.
pub fn needs_sensor_develop(code: &str) -> String {
    pick(
        code,
        "HDR needs a RAW developed from its sensor data: show the RAW and switch on \"Develop from sensor data\" in \
         the RAW panel of the workspace layout",
        "HDR cần ảnh RAW được phát triển từ dữ liệu cảm biến: hãy mở ảnh RAW và bật \"Phát triển từ dữ liệu cảm biến\" \
         ở mục RAW (bố cục không gian làm việc)",
    )
}

/// Why a photo with a removed object gave no HDR JPEG.
pub fn hdr_removal(code: &str) -> String {
    pick(
        code,
        "Turn off the object removal to export HDR: the HDR highlights would show the removed object again",
        "Hãy tắt xóa vật thể để xuất HDR: vùng sáng HDR sẽ làm hiện lại vật đã xóa",
    )
}

/// What the status of a finished HDR export adds when a photo has nothing brighter than white.
pub fn no_highlights(code: &str) -> String {
    pick(
        code,
        "No HDR highlights: a photo without them is saved as a normal JPEG.",
        "Không có vùng sáng HDR: ảnh không có vùng này được lưu thành JPEG thường.",
    )
}

/// The entry that exports while a TIFF format is chosen.
pub fn run_tiff(code: &str) -> String {
    pick(code, "Export as TIFF", "Xuất thành TIFF")
}

/// The entry that exports while a PNG format is chosen.
pub fn run_png(code: &str) -> String {
    pick(code, "Export as PNG", "Xuất thành PNG")
}

/// The name of the submenu of the export presets.
pub fn presets_menu(code: &str) -> String {
    pick(code, "Presets", "Preset xuất")
}

/// Why an export made no file when the sidecar of the photo could not be read.
pub fn photo_info_unreadable(code: &str, detail: &str) -> String {
    pick(
        code,
        &format!("The photo information could not be read: {detail}"),
        &format!("Không đọc được thông tin ảnh: {detail}"),
    )
}

/// The status line while the model enlarges a photo.
pub fn enlarging(code: &str, file: &str, upscale: Upscale, percent: u8) -> String {
    let factor = upscale.factor();
    pick(
        code,
        &format!("Exporting {file}: enlarging {factor}x, {percent}% (takes minutes)..."),
        &format!("Đang xuất {file}: đang phóng to {factor}x, {percent}% (mất vài phút)..."),
    )
}

/// What the question of a batch export adds while the photos are enlarged.
pub fn enlarge_question(code: &str, upscale: Upscale) -> String {
    let factor = upscale.factor();
    pick(
        code,
        &format!("Each photo is enlarged {factor}x with a local model. This takes minutes for each photo."),
        &format!("Mỗi ảnh được phóng to {factor}x bằng mô hình chạy trên máy. Mỗi ảnh mất vài phút."),
    )
}

/// Why an export with an enlargement made no file.
pub fn upscale_not_installed(code: &str) -> String {
    pick(
        code,
        "The model that enlarges photos is not installed; switch \"Enlarge\" off in the export options",
        "Chưa cài mô hình phóng to ảnh; hãy tắt \"Phóng to\" trong tùy chọn xuất",
    )
}

pub fn upscale_too_large(code: &str) -> String {
    pick(
        code,
        "The enlarged picture would be too large (at most 400 megapixels, 65535 pixels a side)",
        "Ảnh phóng to sẽ quá lớn (tối đa 400 megapixel, 65535 pixel mỗi cạnh)",
    )
}

pub fn upscale_memory(code: &str) -> String {
    pick(
        code,
        "Not enough free memory to enlarge the photo",
        "Không đủ bộ nhớ trống để phóng to ảnh",
    )
}

pub fn upscale_failed(code: &str, detail: &str) -> String {
    pick(
        code,
        &format!("The photo could not be enlarged: {detail}"),
        &format!("Không phóng to được ảnh: {detail}"),
    )
}

/// Why an export with a watermark made no file.
pub fn watermark_failed(code: &str, detail: &str) -> String {
    pick(
        code,
        &format!("The watermark could not be drawn: {detail}"),
        &format!("Không vẽ được watermark: {detail}"),
    )
}

/// Why an export made no file when the lens database gives no profile for the photo; `reason` is a whole sentence.
pub fn lens_database_refused(code: &str, reason: &str) -> String {
    pick(
        code,
        &format!(
            "{reason} Turn off \"Correct with the lens database\" in the Lens corrections panel of the workspace layout to export it."
        ),
        &format!(
            "{reason} Hãy tắt \"Chỉnh theo cơ sở dữ liệu ống kính\" ở mục Hiệu chỉnh ống kính (bố cục không gian làm việc) để xuất ảnh."
        ),
    )
}

/// Why an export made no file when the lens profile inside the file cannot be used; `reason` is a whole sentence,
/// `None` when the file carries no profile.
pub fn lens_profile_refused(code: &str, reason: Option<&str>) -> String {
    let reason = reason.map_or_else(
        || pick(code, "The file has no lens profile.", "Tệp không có hồ sơ ống kính."),
        str::to_owned,
    );
    pick(
        code,
        &format!(
            "{reason} Turn off \"Use the lens profile in the file\" in the Lens corrections panel of the workspace layout to export it."
        ),
        &format!(
            "{reason} Hãy tắt \"Dùng hồ sơ ống kính trong tệp\" ở mục Hiệu chỉnh ống kính (bố cục không gian làm việc) để xuất ảnh."
        ),
    )
}

/// Shown when `export.json` cannot be read: a stored watermark is not known then.
pub fn settings_not_read(code: &str) -> String {
    pick(
        code,
        "Export settings could not be read: exports use the defaults, without a watermark",
        "Không đọc được thiết lập xuất: dùng mặc định, không đóng watermark",
    )
}

/// Shown when a read of `export.json` failed and may work the next time.
pub fn settings_read_again(code: &str) -> String {
    pick(
        code,
        "Export settings could not be read: each export reads them again",
        "Không đọc được thiết lập xuất: mỗi lần xuất sẽ đọc lại",
    )
}

/// Why an export made no file when `export.json` could not be read.
pub fn settings_unreadable(code: &str) -> String {
    pick(
        code,
        "Export settings could not be read, so nothing was exported. Try again",
        "Không đọc được thiết lập xuất nên chưa xuất ảnh. Hãy thử lại",
    )
}

/// Shown once when `export.json` cannot be written.
pub fn settings_not_saved(code: &str) -> String {
    pick(
        code,
        "Export settings could not be saved",
        "Không lưu được thiết lập xuất",
    )
}

/// The entry of the Export submenu that opens the options dialog.
pub fn with_options(code: &str) -> String {
    pick(code, "Export with options…", "Xuất với tùy chọn…")
}

/// The button of the workspace panels that opens the options dialog.
pub fn options_button(code: &str) -> String {
    pick(code, "Export options…", "Tùy chọn xuất…")
}

/// The entry of the Export submenu that switches the set up watermark on and off.
pub fn watermark_toggle(code: &str) -> String {
    pick(code, "Watermark", "Watermark")
}

/// Another window stored a preset of this name while the dialog was open.
pub fn preset_name_taken(code: &str, name: &str) -> String {
    pick(
        code,
        &format!("The preset \"{name}\" was changed meanwhile and was not replaced"),
        &format!("Preset \"{name}\" vừa bị thay đổi nên chưa được thay"),
    )
}

/// A preset could not be saved or deleted.
pub fn presets_not_saved(code: &str) -> String {
    pick(
        code,
        "The export presets could not be saved",
        "Không lưu được preset xuất",
    )
}

pub fn show_photo(code: &str) -> String {
    pick(code, "Show photo in Explorer", "Hiện ảnh trong Explorer")
}

pub fn open_export_folder(code: &str) -> String {
    pick(code, "Open export folder", "Mở thư mục xuất")
}

pub fn explorer_failed(code: &str) -> String {
    pick(
        code,
        "Explorer could not show it: the file or folder is not there any more, or Explorer did not start",
        "Explorer không mở được: tệp hoặc thư mục không còn nữa, hoặc Explorer không khởi động được",
    )
}
