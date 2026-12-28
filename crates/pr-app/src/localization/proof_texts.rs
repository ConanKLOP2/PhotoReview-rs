//! Rust-only, no C# counterpart: the texts of soft proofing and of camera profiles, in English and Vietnamese.

use pr_core::settings::colour_settings::RenderingIntent;
use pr_imaging::raw_linear::{
    CAMERA_PROFILE_LOST, CAMERA_PROFILE_OTHER, CAMERA_PROFILE_WITH_NOISE, CAMERA_SPACE_UNAVAILABLE_MESSAGE,
    OWN_DNG_CAMERA_SPACE_MESSAGE,
};

use super::{fixed, pick_with as pick};
use crate::coordinators::proof::ProofFault;

/// The menu entry.
pub fn menu(code: &str) -> String {
    fixed(code, "Soft proof", "Xem thử bản in")
}

/// The title of the panel.
pub fn panel(code: &str) -> String {
    fixed(code, "Proof", "Xem thử")
}

pub fn proof_on(code: &str) -> String {
    fixed(code, "Show proof", "Bật xem thử")
}

pub fn badge(code: &str, name: &str) -> String {
    pick(code, || format!("Proof: {name}"), || format!("Xem thử: {name}"))
}

pub fn no_profile(code: &str) -> String {
    fixed(code, "No profile chosen.", "Chưa chọn hồ sơ màu.")
}

pub fn choose(code: &str) -> String {
    fixed(code, "Choose profile file…", "Chọn tệp hồ sơ màu…")
}

pub fn choose_title(code: &str) -> String {
    fixed(
        code,
        "Choose a printer or paper profile",
        "Chọn hồ sơ màu máy in hoặc giấy",
    )
}

pub fn installed(code: &str) -> String {
    fixed(code, "Installed profiles", "Hồ sơ màu đã cài")
}

pub fn intent_title(code: &str) -> String {
    fixed(code, "Rendering intent", "Cách quy đổi màu")
}

pub fn intent(code: &str, intent: RenderingIntent) -> String {
    match intent {
        RenderingIntent::Perceptual => fixed(code, "Perceptual", "Cảm nhận"),
        RenderingIntent::Relative => fixed(code, "Relative", "Tương đối"),
        RenderingIntent::Saturation => fixed(code, "Saturation", "Bão hòa"),
        RenderingIntent::Absolute => fixed(code, "Absolute", "Tuyệt đối"),
    }
}

pub fn black_point(code: &str) -> String {
    fixed(code, "Black point compensation", "Bù điểm đen")
}

pub fn paper(code: &str) -> String {
    fixed(code, "Simulate paper white", "Giả lập màu giấy")
}

pub fn warning(code: &str) -> String {
    fixed(code, "Gamut warning", "Báo màu ngoài gam")
}

pub fn monitor(code: &str) -> String {
    fixed(code, "Manage monitor colours", "Quản lý màu màn hình")
}

pub fn fault(code: &str, fault: ProofFault) -> String {
    match fault {
        ProofFault::Missing => fixed(
            code,
            "Proof off: the profile file is missing.",
            "Đã tắt xem thử: không còn tệp hồ sơ màu.",
        ),
        ProofFault::Unreadable => fixed(
            code,
            "Proof off: the profile file cannot be read.",
            "Đã tắt xem thử: không đọc được tệp hồ sơ màu.",
        ),
        ProofFault::Damaged => fixed(
            code,
            "Proof off: the profile is damaged.",
            "Đã tắt xem thử: hồ sơ màu bị hỏng.",
        ),
        ProofFault::Unsupported => fixed(
            code,
            "Proof off: this kind of profile is not supported.",
            "Đã tắt xem thử: không hỗ trợ loại hồ sơ màu này.",
        ),
    }
}

pub fn effect_failed(code: &str) -> String {
    fixed(
        code,
        "Colour conversion is off: the graphics device refused it.",
        "Đã tắt quy đổi màu: thiết bị đồ họa không thực hiện được.",
    )
}

pub fn camera_choose(code: &str) -> String {
    fixed(
        code,
        "Camera profile (experimental): choose a file…",
        "Hồ sơ máy ảnh (thử nghiệm): chọn tệp…",
    )
}

pub fn camera_choose_title(code: &str) -> String {
    fixed(code, "Choose a camera profile (DCP)", "Chọn hồ sơ máy ảnh (DCP)")
}

pub fn camera_none(code: &str) -> String {
    fixed(code, "Camera profile: none", "Hồ sơ máy ảnh: không dùng")
}

/// The line with the name the profile file gives itself.
pub fn camera_name(code: &str, name: &str) -> String {
    if name.is_empty() {
        return fixed(code, "The profile has no name.", "Hồ sơ không có tên.");
    }
    pick(code, || format!("Profile: {name}"), || format!("Hồ sơ: {name}"))
}

pub fn camera_copyright(code: &str, copyright: &str) -> String {
    pick(
        code,
        || format!("Copyright: {copyright}"),
        || format!("Bản quyền: {copyright}"),
    )
}

/// A profile is chosen whose file was not read (yet).
pub fn camera_chosen(code: &str) -> String {
    fixed(code, "A camera profile is chosen.", "Đã chọn hồ sơ máy ảnh.")
}

pub fn camera_noise_note(code: &str) -> String {
    fixed(
        code,
        "A camera profile and AI noise reduction cannot be on together.",
        "Không thể bật cùng lúc hồ sơ máy ảnh và khử nhiễu AI.",
    )
}

pub fn camera_confirm_title(code: &str) -> String {
    fixed(code, "Camera profile", "Hồ sơ máy ảnh")
}

pub fn camera_confirm_noise_off(code: &str) -> String {
    fixed(
        code,
        "AI noise reduction cannot be used with a camera profile and will be switched off. Continue?",
        "Khử nhiễu AI không dùng được cùng hồ sơ máy ảnh và sẽ bị tắt. Tiếp tục?",
    )
}

pub fn camera_confirm_profile_off(code: &str) -> String {
    fixed(
        code,
        "AI noise reduction cannot be used with a camera profile. The profile will be switched off. Continue?",
        "Khử nhiễu AI không dùng được cùng hồ sơ máy ảnh. Hồ sơ sẽ bị tắt. Tiếp tục?",
    )
}

pub fn camera_not_used(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The camera profile was not chosen: {detail}"),
        || format!("Chưa chọn được hồ sơ máy ảnh: {detail}"),
    )
}

/// The step of the history that changed the profile.
pub fn camera_history(code: &str, on: bool) -> String {
    if on {
        fixed(code, "Camera profile", "Hồ sơ máy ảnh")
    } else {
        fixed(code, "Camera profile off", "Bỏ hồ sơ máy ảnh")
    }
}

/// `reason` in the UI language when it is one of a camera profile.
pub fn camera_reason(code: &str, reason: &str) -> Option<String> {
    if let Some(cameras) = reason.strip_prefix(CAMERA_PROFILE_OTHER) {
        return Some(pick(
            code,
            || format!("the camera profile is for another camera: {cameras}"),
            || format!("hồ sơ máy ảnh dành cho máy khác: {cameras}"),
        ));
    }
    let (english, vietnamese) = match reason {
        CAMERA_PROFILE_LOST => (
            "the camera profile of this edit is missing or damaged",
            "hồ sơ máy ảnh của bản chỉnh này bị mất hoặc hỏng",
        ),
        CAMERA_PROFILE_WITH_NOISE => (
            "a camera profile and AI noise reduction cannot be on together",
            "không thể bật cùng lúc hồ sơ máy ảnh và khử nhiễu AI",
        ),
        CAMERA_SPACE_UNAVAILABLE_MESSAGE => (
            "this RAW decoder cannot give the camera colours a profile needs",
            "bộ giải mã RAW này không cho được màu gốc của máy ảnh mà hồ sơ cần",
        ),
        OWN_DNG_CAMERA_SPACE_MESSAGE => (
            "this DNG holds sRGB colours, so a camera profile does not apply",
            "tệp DNG này chứa màu sRGB nên không áp dụng được hồ sơ máy ảnh",
        ),
        _ => return None,
    };
    Some(fixed(code, english, vietnamese))
}
