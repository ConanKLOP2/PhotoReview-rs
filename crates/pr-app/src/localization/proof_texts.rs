//! Rust-only, no C# counterpart: the texts of soft proofing, in English and Vietnamese.

use pr_core::settings::colour_settings::RenderingIntent;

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
