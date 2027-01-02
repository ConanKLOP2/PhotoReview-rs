//! Rust-only (no C# counterpart): the texts of people, in English and Vietnamese.

use super::{fixed, pick_with as pick};

pub fn panel(code: &str) -> String {
    fixed(code, "People", "Người")
}

pub fn reading(code: &str) -> String {
    fixed(code, "Reading...", "Đang đọc...")
}

pub fn unreadable(code: &str) -> String {
    fixed(
        code,
        "The stored face data could not be read. Deleting all of it starts over.",
        "Không đọc được dữ liệu khuôn mặt đã lưu. Xóa tất cả để làm lại.",
    )
}

pub fn off(code: &str) -> String {
    fixed(
        code,
        "People is off. When on, it finds faces in your photos so that you can name people and see their photos.",
        "Mục Người đang tắt. Khi bật, ứng dụng tìm khuôn mặt trong ảnh để bạn đặt tên và xem ảnh của từng người.",
    )
}

pub fn turn_on(code: &str) -> String {
    fixed(code, "Turn on...", "Bật...")
}

pub fn consent_title(code: &str) -> String {
    fixed(code, "Turn on People", "Bật mục Người")
}

pub fn consent_question(code: &str) -> String {
    fixed(
        code,
        "Faces are biometric data. They are found and stored only on this PC, never sent anywhere, and not written \
         into your photos or XMP files.\n\nUse this only to sort your own photos. People in the photos may have rights \
         under the law where you live.\n\nYou can delete everything at any time.\n\nTurn on?",
        "Khuôn mặt là dữ liệu sinh trắc học. Chúng chỉ được tìm và lưu trên máy tính này, không bao giờ được gửi đi \
         đâu, và không được ghi vào ảnh hay tệp XMP.\n\nChỉ dùng để sắp xếp ảnh của chính bạn. Người trong ảnh có thể \
         có quyền theo pháp luật nơi bạn sống.\n\nBạn có thể xóa tất cả bất cứ lúc nào.\n\nBật?",
    )
}

pub fn turn_off(code: &str) -> String {
    fixed(code, "Turn off...", "Tắt...")
}

pub fn turn_off_title(code: &str) -> String {
    fixed(code, "Turn off People", "Tắt mục Người")
}

pub fn turn_off_question(code: &str) -> String {
    fixed(
        code,
        "People will be turned off.\n\nAlso delete all face data, names included? Choose No to keep it.",
        "Mục Người sẽ được tắt.\n\nXóa luôn tất cả dữ liệu khuôn mặt, kể cả tên? Chọn Không để giữ lại.",
    )
}

pub fn delete_all(code: &str) -> String {
    fixed(code, "Delete all face data...", "Xóa tất cả dữ liệu khuôn mặt...")
}

pub fn delete_all_title(code: &str) -> String {
    fixed(code, "Delete all face data", "Xóa tất cả dữ liệu khuôn mặt")
}

pub fn delete_all_question(code: &str) -> String {
    fixed(
        code,
        "Delete all faces and names? This turns People off and cannot be undone. Your photos are not changed.",
        "Xóa tất cả khuôn mặt và tên? Mục Người sẽ tắt và không thể hoàn tác. Ảnh của bạn không thay đổi.",
    )
}

pub fn delete_failed(code: &str) -> String {
    fixed(
        code,
        "Some face data could not be deleted. Try again.",
        "Chưa xóa được một phần dữ liệu khuôn mặt. Hãy thử lại.",
    )
}

pub fn save_failed(code: &str) -> String {
    fixed(
        code,
        "The face data could not be saved.",
        "Không lưu được dữ liệu khuôn mặt.",
    )
}

pub fn find(code: &str) -> String {
    fixed(code, "Find faces", "Tìm khuôn mặt")
}

pub fn stop(code: &str) -> String {
    fixed(code, "Stop", "Dừng")
}

pub fn stopping(code: &str) -> String {
    fixed(code, "Stopping...", "Đang dừng...")
}

pub fn progress(code: &str, done: usize, total: usize) -> String {
    pick(
        code,
        || format!("{done} of {total} photos"),
        || format!("{done}/{total} ảnh"),
    )
}

pub fn scanned(code: &str, photos: usize, faces: usize) -> String {
    pick(
        code,
        || format!("Photos looked at: {photos}. Faces found: {faces}."),
        || format!("Đã xem {photos} ảnh, tìm thấy {faces} khuôn mặt."),
    )
}

pub fn skipped(code: &str, unreadable: usize, cloud_only: usize) -> String {
    pick(
        code,
        || format!("Skipped: {unreadable} unreadable, {cloud_only} only in the cloud."),
        || format!("Bỏ qua: {unreadable} ảnh không đọc được, {cloud_only} ảnh chỉ có trên đám mây."),
    )
}

pub fn detector(code: &str) -> String {
    fixed(code, "face detector", "mô hình tìm khuôn mặt")
}

pub fn recogniser(code: &str) -> String {
    fixed(code, "face recogniser", "mô hình nhận dạng khuôn mặt")
}

/// `models`: the names of [`detector`] and [`recogniser`] that are missing.
pub fn missing_models(code: &str, models: &[String]) -> String {
    pick(
        code,
        || {
            let names = models.join(", ");
            format!("Not installed: {names}. Get it in Develop, panel AI models.")
        },
        || {
            let names = models.join(", ");
            format!("Chưa cài: {names}. Tải ở Develop, mục Mô hình AI.")
        },
    )
}

pub fn unavailable(code: &str) -> String {
    fixed(
        code,
        "The face models cannot run on this PC.",
        "Máy này không chạy được mô hình khuôn mặt.",
    )
}

pub fn scan_failed(code: &str) -> String {
    fixed(code, "Finding faces failed.", "Tìm khuôn mặt bị lỗi.")
}

pub fn busy(code: &str) -> String {
    fixed(
        code,
        "Another long job runs. Try again when it is done.",
        "Đang có việc khác chạy. Hãy thử lại khi xong.",
    )
}

pub fn none_yet(code: &str) -> String {
    fixed(code, "No faces yet.", "Chưa có khuôn mặt nào.")
}

pub fn unnamed(code: &str) -> String {
    fixed(code, "Unnamed", "Chưa đặt tên")
}

pub fn tile(name: &str, photos: usize) -> String {
    format!("{name} ({photos})")
}

pub fn tile_tip(code: &str, name: &str, photos: usize) -> String {
    pick(
        code,
        || format!("{name}: {photos} photos. Click to show them, right-click for actions."),
        || format!("{name}: {photos} ảnh. Bấm để xem, bấm chuột phải để thao tác."),
    )
}

pub fn more_actions(code: &str) -> String {
    fixed(code, "Actions", "Thao tác")
}

pub fn more(code: &str, people: usize) -> String {
    pick(
        code,
        || format!("and {people} more"),
        || format!("và {people} người nữa"),
    )
}

pub fn rename(code: &str) -> String {
    fixed(code, "Name...", "Đặt tên...")
}

pub fn name_label(code: &str) -> String {
    fixed(code, "Name:", "Tên:")
}

pub fn merge(code: &str) -> String {
    fixed(code, "Merge into...", "Gộp vào...")
}

pub fn merge_into_which(code: &str) -> String {
    fixed(code, "Merge into which person?", "Gộp vào người nào?")
}

pub fn merge_title(code: &str) -> String {
    fixed(code, "Merge people", "Gộp người")
}

pub fn merge_question(code: &str, from: &str, into: &str) -> String {
    pick(
        code,
        || format!("Merge \"{from}\" into \"{into}\"? This cannot be undone."),
        || format!("Gộp \"{from}\" vào \"{into}\"? Không thể hoàn tác."),
    )
}

pub fn delete_person(code: &str) -> String {
    fixed(code, "Delete person...", "Xóa người này...")
}

pub fn delete_person_title(code: &str) -> String {
    fixed(code, "Delete person", "Xóa người")
}

pub fn delete_person_question(code: &str, name: &str) -> String {
    pick(
        code,
        || format!("Delete \"{name}\"? The name is forgotten; your photos are not changed."),
        || format!("Xóa \"{name}\"? Tên sẽ bị quên; ảnh của bạn không thay đổi."),
    )
}

pub fn not_this_person(code: &str) -> String {
    fixed(code, "Not this person", "Không phải người này")
}

pub fn back(code: &str) -> String {
    fixed(code, "Back to the folder", "Quay lại thư mục")
}

pub fn close_menu(code: &str) -> String {
    fixed(code, "Close", "Đóng")
}

pub fn cancel(code: &str) -> String {
    fixed(code, "Cancel", "Huỷ")
}
