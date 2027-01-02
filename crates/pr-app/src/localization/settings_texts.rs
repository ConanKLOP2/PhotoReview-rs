//! Rust-only, no C# counterpart: texts of the Settings save, in English and Vietnamese.

use super::fixed;

/// Save was taken but `config.json` was not written.
pub fn session_only(code: &str) -> String {
    fixed(
        code,
        "config.json could not be read or backed up, so it was left as it is. These settings apply until PhotoReview is closed and are not saved.",
        "Không đọc hoặc sao lưu được config.json nên tệp được giữ nguyên. Cài đặt này chỉ có hiệu lực đến khi đóng PhotoReview và không được lưu lại.",
    )
}
