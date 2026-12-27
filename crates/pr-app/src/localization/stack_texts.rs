//! Rust-only (no C# counterpart): the texts of stacks, in English and Vietnamese.

use super::pick_with as pick;

pub fn not_followed(code: &str, detail: &str) -> String {
    pick(
        code,
        || format!("The stacks did not follow the file: {detail}."),
        || format!("Stack ảnh không đi theo tệp: {detail}."),
    )
}
