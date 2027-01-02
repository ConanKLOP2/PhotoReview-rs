//! Rust-only, no C# counterpart: the texts of "Save settings to XMP", in English and Vietnamese.

use super::fixed;
use pr_core::metadata::{LeftOut, SettingsRefusal};

/// The on/off entry of the menu.
pub fn switch(code: &str) -> String {
    fixed(code, "Allow saving settings to XMP", "Cho phép lưu thông số vào XMP")
}

pub fn save(code: &str) -> String {
    fixed(code, "Save settings to XMP…", "Lưu thông số vào XMP…")
}

pub fn remove(code: &str) -> String {
    fixed(code, "Remove saved settings", "Gỡ thông số đã lưu")
}

/// The title of the question.
pub fn title(code: &str) -> String {
    fixed(code, "Save settings to XMP", "Lưu thông số vào XMP")
}

fn left_out_name(code: &str, what: LeftOut) -> String {
    let (english, vietnamese) = match what {
        LeftOut::WhiteBalance => ("white balance", "cân bằng trắng"),
        LeftOut::SensorDevelopment => ("sensor development values", "thông số phát triển từ cảm biến"),
        LeftOut::Crop => ("crop", "cắt ảnh"),
        LeftOut::Turns => ("rotation", "xoay"),
        LeftOut::Straighten => ("straighten", "chỉnh thẳng"),
        LeftOut::Perspective => ("perspective", "phối cảnh"),
        LeftOut::Masks => ("masks and brush", "vùng chỉnh và cọ"),
        LeftOut::SomeMasks => (
            "some masks (brush, range, whole photo, picture or tilted ellipse)",
            "một số vùng chỉnh (cọ, dải sáng/màu, cả ảnh, vùng theo ảnh hoặc elip nghiêng)",
        ),
        LeftOut::Spots => ("spot removal", "xóa mụn"),
        LeftOut::SharpenThreshold => ("sharpening threshold", "ngưỡng làm nét"),
        LeftOut::AiNoise => ("AI noise reduction", "khử nhiễu AI"),
        LeftOut::Lens => ("lens corrections", "chỉnh ống kính"),
    };
    fixed(code, english, vietnamese)
}

fn listed(code: &str, left_out: &[LeftOut]) -> String {
    left_out
        .iter()
        .map(|&what| left_out_name(code, what))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The question before the sidecar of `file` is written; `placed`: a crop or a mask is among what is written.
pub fn question(code: &str, file: &str, left_out: &[LeftOut], placed: bool) -> String {
    let mut text = fixed(
        code,
        &format!(
            "Save the settings of {file} to its XMP file?\n\nOther software will show a similar look, not the same one; this has not been tried in Lightroom. A slider that is not written takes that program's own default (in Lightroom, for example, sharpening and colour noise reduction)."
        ),
        &format!(
            "Lưu thông số của {file} vào tệp XMP của ảnh?\n\nPhần mềm khác sẽ hiện ảnh gần giống, không giống hệt; chưa thử trong Lightroom. Thanh trượt không được ghi sẽ nhận giá trị mặc định của phần mềm đó (ví dụ trong Lightroom là làm nét và khử nhiễu màu)."
        ),
    );
    if placed {
        text.push_str(&fixed(
            code,
            "\n\nCrop, straighten and masks are placed by this app's own calculation: check them in the other program. Its falloff and tones of a mask differ.",
            "\n\nVị trí cắt, chỉnh thẳng và vùng chỉnh do app này tự tính: hãy kiểm tra lại trong phần mềm kia. Độ chuyển mềm và sắc độ của vùng chỉnh sẽ khác.",
        ));
    }
    if !left_out.is_empty() {
        let names = listed(code, left_out);
        text.push_str(&fixed(
            code,
            &format!("\n\nNot written: {names}."),
            &format!("\n\nKhông được ghi: {names}."),
        ));
    }
    text.push_str(&fixed(
        code,
        "\n\nA program that already has its own unsaved edits of this photo may replace these settings when it reads the file.",
        "\n\nPhần mềm đang giữ chỉnh sửa chưa lưu của ảnh này có thể thay các thông số này khi đọc tệp.",
    ));
    text
}

/// No value of the photo can be written. The sidecar is not read for this, so it only may hold earlier settings.
pub fn nothing_to_write(code: &str, left_out: &[LeftOut]) -> String {
    let mut text = if left_out.is_empty() {
        fixed(
            code,
            "No settings to save: every value that can be written is zero.",
            "Không có gì để lưu: mọi thông số ghi được đều bằng 0.",
        )
    } else {
        let names = listed(code, left_out);
        fixed(
            code,
            &format!("No settings to save: these cannot be written: {names}."),
            &format!("Không có gì để lưu: không ghi được: {names}."),
        )
    };
    text.push_str(&fixed(
        code,
        " Settings saved earlier, if any, stay in the XMP file; \"Remove saved settings\" takes them out.",
        " Thông số đã lưu trước đó (nếu có) vẫn còn trong tệp XMP; dùng \"Gỡ thông số đã lưu\" để gỡ.",
    ));
    text
}

/// Why the photo gets no settings.
pub fn refused(code: &str, refusal: SettingsRefusal) -> String {
    match refusal {
        SettingsRefusal::NotARaw => fixed(
            code,
            "settings are saved for a RAW only (not JPEG or DNG); for a pair, show the RAW",
            "chỉ lưu thông số cho ảnh RAW (không phải JPEG hay DNG); với cặp ảnh, hãy hiện ảnh RAW",
        ),
        SettingsRefusal::SharedSidecar => fixed(
            code,
            "two RAW files have this name and share one XMP file",
            "hai tệp RAW cùng tên này dùng chung một tệp XMP",
        ),
        SettingsRefusal::SidecarOfAnotherImage => fixed(
            code,
            "the XMP file of this name belongs to another image",
            "tệp XMP tên này thuộc về ảnh khác",
        ),
    }
}

/// The on/off switch could not be kept.
pub fn switch_not_saved(code: &str, detail: &str) -> String {
    fixed(
        code,
        &format!("The XMP settings switch was not saved ({detail})."),
        &format!("Chưa lưu được công tắc lưu thông số vào XMP ({detail})."),
    )
}

pub fn switched_off(code: &str) -> String {
    fixed(
        code,
        "saving settings to XMP is switched off",
        "đã tắt việc lưu thông số vào XMP",
    )
}

/// The sidecar says the photo was turned in another program.
pub fn turned(code: &str) -> String {
    fixed(
        code,
        "the XMP file says the photo was turned in another program, so the masks cannot be placed",
        "tệp XMP cho biết ảnh đã được xoay trong phần mềm khác nên không đặt đúng được vùng chỉnh",
    )
}

/// The sidecar holds settings that are not the app's own.
pub fn foreign(code: &str) -> String {
    fixed(
        code,
        "the XMP file holds settings of another program, or they were changed; it was left as it is",
        "tệp XMP có thông số của phần mềm khác, hoặc đã bị sửa; tệp được giữ nguyên",
    )
}

pub fn saved(code: &str, file: &str) -> String {
    fixed(
        code,
        &format!("Settings saved to the XMP file of {file}."),
        &format!("Đã lưu thông số vào tệp XMP của {file}."),
    )
}

pub fn removed(code: &str, file: &str) -> String {
    fixed(
        code,
        &format!("Saved settings removed from the XMP file of {file}."),
        &format!("Đã gỡ thông số khỏi tệp XMP của {file}."),
    )
}

pub fn restored(code: &str, file: &str) -> String {
    fixed(
        code,
        &format!("Undone: the settings in the XMP file of {file} are as before."),
        &format!("Đã hoàn tác: thông số trong tệp XMP của {file} trở lại như trước."),
    )
}

/// The file already says so.
pub fn unchanged(code: &str, file: &str) -> String {
    fixed(
        code,
        &format!("The XMP file of {file} needed no change."),
        &format!("Tệp XMP của {file} không cần thay đổi."),
    )
}

pub fn failed(code: &str, file: &str, reason: &str) -> String {
    fixed(
        code,
        &format!("Settings of {file} not changed in the XMP file: {reason}."),
        &format!("Chưa đổi được thông số trong tệp XMP của {file}: {reason}."),
    )
}
