//! Rust-only (no C# counterpart): the texts of video, in English and Vietnamese.

use super::{fixed, pick_with as pick};
use crate::video::VideoFailure;

pub fn name(code: &str) -> String {
    fixed(code, "Video", "Video")
}

pub fn show_videos(code: &str) -> String {
    fixed(code, "Show videos", "Hiện video")
}

pub fn shown_for_folder(code: &str) -> String {
    fixed(
        code,
        "Videos are listed for this folder only. Turn on \"Show videos\" under More tools to always list them.",
        "Video chỉ được liệt kê trong thư mục này. Bật \"Hiện video\" trong Công cụ thêm để luôn liệt kê.",
    )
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

/// The refusal of a command for one photo.
pub fn this_is_a_video(code: &str) -> String {
    fixed(code, "This is a video", "Đây là video")
}

/// What a batch says about the videos it left out.
pub fn videos_skipped(code: &str, videos: usize) -> String {
    pick(
        code,
        || {
            let noun = if videos == 1 { "video" } else { "videos" };
            format!("{videos} {noun} skipped.")
        },
        || format!("Đã bỏ qua {videos} video."),
    )
}

pub fn open_externally(code: &str) -> String {
    fixed(code, "Open in another program", "Mở bằng chương trình khác")
}

pub fn skipped_in_duplicates(code: &str, videos: usize) -> String {
    pick(
        code,
        || {
            let (noun, verb) = if videos == 1 {
                ("video", "was")
            } else {
                ("videos", "were")
            };
            format!("{videos} {noun} {verb} not compared.")
        },
        || format!("Không so sánh {videos} video."),
    )
}

pub fn codec_line(code: &str, codec: &str) -> String {
    pick(code, || format!("Codec: {codec}"), || format!("Bộ mã hóa: {codec}"))
}

pub fn install_hint(code: &str, extension: &str) -> String {
    pick(
        code,
        || format!("To play it, install \"{extension}\" from the Microsoft Store."),
        || format!("Để phát video, hãy cài \"{extension}\" từ Microsoft Store."),
    )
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
