//! Pure writer of a Win32 `.res` resource file, included by `build.rs` and `tests/build_res_writer.rs` through `#[path]`: RT_MANIFEST id 1 plus the application icon
//! as an `RT_GROUP_ICON` with id `32512` (`IDI_APPLICATION`, read by `ShellIcons::load`) and its `RT_ICON` images; release builds append `VERSIONINFO` with `append_version`.
//! No file system, environment or `unsafe`; `std` only because it compiles in a build script.
#![allow(dead_code)] // included by build.rs and by tests with #[path]: each includer uses a different subset of the items

/// `RT_ICON`.
pub const RT_ICON: u16 = 3;
/// `RT_GROUP_ICON`.
pub const RT_GROUP_ICON: u16 = 14;
/// `RT_MANIFEST`.
pub const RT_MANIFEST: u16 = 24;
/// The id of the process manifest (`CREATEPROCESS_MANIFEST_RESOURCE_ID`).
pub const PROCESS_MANIFEST_ID: u16 = 1;
/// The id of the application icon group: `IDI_APPLICATION` = 32512 (`MAKEINTRESOURCE(32512)`).
pub const APP_ICON_GROUP_ID: u16 = 32512;
/// `LANG_NEUTRAL` / `SUBLANG_NEUTRAL`: the language id of every resource written here (`0`).
pub const LANGUAGE_NEUTRAL: u16 = 0;

/// Why a `.res` could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResError {
    /// The icon bytes are not an `.ico` file: the header is not `reserved = 0, type = 1`, or `count = 0`.
    NotAnIco(String),
    /// A directory entry points outside the file, or the file is shorter than its directory says.
    Truncated,
    /// More than 65535 images (the count is a `u16`).
    TooManyImages,
}

/// Builds the bytes of a `.res` file: the mandatory empty first resource, `RT_MANIFEST` id [`PROCESS_MANIFEST_ID`] (UTF-8 as given, no BOM), and, when `ico` is `Some`,
/// one `RT_ICON` per image (ids `1..=count`, bytes copied as they are) plus one `RT_GROUP_ICON` with id [`APP_ICON_GROUP_ID`].
/// Every resource header is 4-byte aligned, every data block is zero padded to 4 bytes, integers are little endian.
pub fn build_res(manifest_xml: &str, ico: Option<&[u8]>) -> Result<Vec<u8>, ResError> {
    let mut out = Vec::new();
    push_resource(&mut out, 0, 0, 0, 0, &[]);
    push_resource(
        &mut out,
        RT_MANIFEST,
        PROCESS_MANIFEST_ID,
        MEMORY_FLAGS,
        LANGUAGE_NEUTRAL,
        manifest_xml.as_bytes(),
    );
    if let Some(ico) = ico {
        let images = parse_ico(ico)?;
        let mut group = Vec::with_capacity(6 + images.len() * 14);
        group.extend_from_slice(&0u16.to_le_bytes());
        group.extend_from_slice(&1u16.to_le_bytes());
        group.extend_from_slice(&(images.len() as u16).to_le_bytes());
        for (index, image) in images.iter().enumerate() {
            let id = (index + 1) as u16;
            push_resource(&mut out, RT_ICON, id, MEMORY_FLAGS, LANGUAGE_NEUTRAL, &image.data);
            group.push(image.width);
            group.push(image.height);
            group.push(image.color_count);
            group.push(0);
            group.extend_from_slice(&image.planes.to_le_bytes());
            group.extend_from_slice(&image.bit_count.to_le_bytes());
            group.extend_from_slice(&(image.data.len() as u32).to_le_bytes());
            group.extend_from_slice(&id.to_le_bytes());
        }
        push_resource(
            &mut out,
            RT_GROUP_ICON,
            APP_ICON_GROUP_ID,
            MEMORY_FLAGS,
            LANGUAGE_NEUTRAL,
            &group,
        );
    }
    Ok(out)
}

/// `MOVEABLE | PURE | DISCARDABLE`.
const MEMORY_FLAGS: u16 = 0x1030;

/// Append release-only RT_VERSION id 1 without changing the existing manifest/icon API.
pub fn append_version(out: &mut Vec<u8>, version: &[u8]) {
    push_resource(out, 16, 1, MEMORY_FLAGS, 0x0409, version);
}

/// Appends one resource (32-byte header for numeric type and name, data, zero padding to a multiple of 4).
fn push_resource(out: &mut Vec<u8>, kind: u16, id: u16, memory_flags: u16, language: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&32u32.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&language.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

/// Splits an `.ico` file into its images: `(width, height, colorCount, planes, bitCount, bytes)` in directory order (the `width`/`height`/`colorCount` bytes as stored, `0` = 256 / 256 colours
/// is kept as `0`). `ResError::NotAnIco` for a wrong header, `ResError::Truncated` when an entry's `[imageOffset, imageOffset + bytesInRes)` is not inside `ico`.
pub fn parse_ico(ico: &[u8]) -> Result<Vec<IcoImage>, ResError> {
    if ico.len() < 6 {
        return Err(ResError::NotAnIco(format!(
            "{} bytes is shorter than the 6 byte header",
            ico.len()
        )));
    }
    let word = |at: usize| u16::from_le_bytes([ico[at], ico[at + 1]]);
    if word(0) != 0 || word(2) != 1 {
        return Err(ResError::NotAnIco(format!(
            "header reserved={} type={} (expected 0 and 1)",
            word(0),
            word(2)
        )));
    }
    let count = usize::from(word(4));
    if count == 0 {
        return Err(ResError::NotAnIco("the image count is 0".to_string()));
    }
    let directory_end = 6 + count * 16;
    if ico.len() < directory_end {
        return Err(ResError::Truncated);
    }
    let mut images = Vec::with_capacity(count);
    for index in 0..count {
        let at = 6 + index * 16;
        let size = u32::from_le_bytes([ico[at + 8], ico[at + 9], ico[at + 10], ico[at + 11]]) as usize;
        let offset = u32::from_le_bytes([ico[at + 12], ico[at + 13], ico[at + 14], ico[at + 15]]) as usize;
        let end = offset.checked_add(size).ok_or(ResError::Truncated)?;
        if end > ico.len() {
            return Err(ResError::Truncated);
        }
        images.push(IcoImage {
            width: ico[at],
            height: ico[at + 1],
            color_count: ico[at + 2],
            planes: word(at + 4),
            bit_count: word(at + 6),
            data: ico[offset..end].to_vec(),
        });
    }
    Ok(images)
}

/// One image of an `.ico` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IcoImage {
    /// `bWidth` as stored (`0` means 256).
    pub width: u8,
    /// `bHeight` as stored (`0` means 256).
    pub height: u8,
    /// `bColorCount` as stored.
    pub color_count: u8,
    /// `wPlanes`.
    pub planes: u16,
    /// `wBitCount`.
    pub bit_count: u16,
    /// The image bytes (`dwBytesInRes` of them).
    pub data: Vec<u8>,
}
