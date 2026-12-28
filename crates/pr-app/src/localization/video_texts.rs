//! Rust-only (no C# counterpart): the texts of video, in English and Vietnamese.

use super::fixed;
use crate::video::VideoFailure;

pub fn name(code: &str) -> String {
    fixed(code, "Video", "Video")
}

pub fn show_videos(code: &str) -> String {
    fixed(code, "Show videos", "Hiện video")
}

pub fn play(code: &str) -> String {
    fixed(code, "Play", "Phát")
}

pub fn pause(code: &str) -> String {
    fixed(code, "Pause", "Tạm dừng")
}

pub fn back(code: &str) -> String {
    fixed(code, "Skip back", "Tua lại")
}

pub fn forward(code: &str) -> String {
    fixed(code, "Skip forward", "Tua tới")
}

pub fn mute(code: &str) -> String {
    fixed(code, "Mute", "Tắt tiếng")
}

pub fn unmute(code: &str) -> String {
    fixed(code, "Unmute", "Bật tiếng")
}

pub fn loading(code: &str) -> String {
    fixed(code, "Opening the video...", "Đang mở video...")
}

pub fn photos_only(code: &str) -> String {
    fixed(code, "This command works on photos only.", "Lệnh này chỉ dùng cho ảnh.")
}

pub fn failed(code: &str, file: &str, failure: VideoFailure) -> String {
    let reason = match failure {
        VideoFailure::Unsupported => fixed(
            code,
            "Windows has no decoder for this video",
            "Windows không có bộ giải mã cho video này",
        ),
        VideoFailure::Decode => fixed(code, "the video is damaged", "video bị hỏng"),
        VideoFailure::NoAudio => fixed(code, "the sound cannot be played", "không phát được âm thanh"),
        VideoFailure::NoDevice => fixed(
            code,
            "no device can show the video",
            "không có thiết bị nào hiển thị được video",
        ),
        VideoFailure::Io => fixed(code, "the file cannot be read", "không đọc được tệp"),
    };
    format!("{file}: {reason}.")
}
