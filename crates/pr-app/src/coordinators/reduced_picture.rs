//! Rust-only, no C# counterpart: a small JPEG of a photo as the user edited it, made in memory for what looks at
//! photos without a window (the MCP server, the analysis by the API).
//!
//! It writes no file and adopts no edit, and never gives the unedited photo in place of an edit it cannot draw. The
//! JPEG carries no metadata ([`is_plain_jpeg`]).

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::pixels::PixelBuffer;

use super::develop::EditLook;

/// One reduced picture.
#[derive(Clone, PartialEq, Eq)]
pub struct ReducedPicture {
    pub jpeg: Vec<u8>,
    pub width: i32,
    pub height: i32,
    /// An edit changed the picture.
    pub edited: bool,
}

/// Sizes only: the bytes are the user's photo.
impl std::fmt::Debug for ReducedPicture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReducedPicture")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.jpeg.len())
            .field("edited", &self.edited)
            .finish()
    }
}

/// Why there is no picture. The texts come from the system and may name files: they are not for logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReducedPictureError {
    Canceled,
    /// There is no file at the path.
    Missing,
    Unreadable(String),
    /// The saved edit of the photo cannot be read.
    EditUnreadable,
    /// The edit can be read, but would not be drawn whole.
    EditNotDrawable(String),
}

/// Makes reduced pictures.
pub trait ReducedPictureSource: Send + Sync {
    /// The photo at `photo` with its edit, its longer side at most `longest_side`. `held`: the look the window shows
    /// for this photo, which wins over the saved one. Call it on a worker only.
    fn render(
        &self,
        photo: &str,
        held: Option<EditLook>,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError>;
}

/// A photo of a page, with what the window knows about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhotoToPrint {
    pub path: String,
    /// The look the window shows for this photo, which wins over the saved one.
    pub held: Option<EditLook>,
}

/// The pixels of a photo with its edit, for a page. The export watermark is not on it.
#[derive(Debug, Clone)]
pub struct PagePicture {
    pub pixels: Arc<PixelBuffer>,
    /// Made from the preview of a RAW.
    pub preview_only: bool,
    /// Size of the edited picture before it was reduced: what says how sharp it prints.
    pub original_width: i32,
    pub original_height: i32,
}

/// Gives the pictures of a page, refused where an export is; never the unedited photo in place of an edit.
pub trait PagePhotoSource: Send + Sync {
    /// `photo` with its edit for each of `sizes` (a longest side, never enlarged), in that order, from one decode.
    /// Call it on a worker only.
    fn picture_sizes(
        &self,
        photo: &PhotoToPrint,
        sizes: &[i32],
        cancel: &CancelToken,
    ) -> Result<Vec<PagePicture>, ReducedPictureError>;

    /// [`Self::picture_sizes`] for one size.
    fn picture(
        &self,
        photo: &PhotoToPrint,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<PagePicture, ReducedPictureError> {
        self.picture_sizes(photo, &[longest_side], cancel)?
            .pop()
            .ok_or_else(|| ReducedPictureError::Unreadable("no picture was made".to_owned()))
    }
}

/// `bytes` is a JPEG with no metadata segment before its image data: none of APP1 to APP13 (EXIF, XMP, IPTC, colour
/// profile and the like) and no comment. APP0 (JFIF) and APP14 are fine. A cut or malformed input is `false`.
pub fn is_plain_jpeg(bytes: &[u8]) -> bool {
    let Some(mut rest) = bytes.strip_prefix(&[0xFF, 0xD8]) else {
        return false;
    };
    loop {
        let Some(after) = rest.strip_prefix(&[0xFF]) else {
            return false;
        };
        // Any number of fill bytes may come before the marker.
        let Some(at) = after.iter().position(|&byte| byte != 0xFF) else {
            return false;
        };
        let Some((&marker, body)) = after.get(at..).and_then(<[u8]>::split_first) else {
            return false;
        };
        // Stuffing, a marker without a length, or the end of an image that has no data.
        if matches!(marker, 0x00 | 0x01 | 0xD0..=0xD9) {
            return false;
        }
        let Some(&[high, low]) = body.get(..2) else {
            return false;
        };
        // The length counts its own two bytes.
        let length = usize::from(u16::from_be_bytes([high, low]));
        let Some(next) = body.get(length..).filter(|_| length >= 2) else {
            return false;
        };
        match marker {
            // Start of scan.
            0xDA => return true,
            0xE1..=0xED | 0xFE => return false,
            _ => rest = next,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_plain_jpeg;

    /// SOI, one segment for each marker (four bytes of body), then a start of scan.
    fn jpeg(markers: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0xFF, 0xD8];
        for &marker in markers {
            bytes.extend_from_slice(&[0xFF, marker, 0x00, 0x06, 1, 2, 3, 4]);
        }
        bytes.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 9, 0xFF, 0xD9]);
        bytes
    }

    #[test]
    fn a_jpeg_without_metadata_segments_is_plain() {
        for markers in [&[][..], &[0xE0], &[0xEE], &[0xE0, 0xDB, 0xC0, 0xC4, 0xDD]] {
            assert!(is_plain_jpeg(&jpeg(markers)), "{markers:02X?}");
        }
        assert!(
            is_plain_jpeg(&[0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0xDA, 0x00, 0x02]),
            "fill bytes"
        );
    }

    #[test]
    fn any_app1_to_app13_segment_or_comment_is_not_plain() {
        for marker in (0xE1..=0xED).chain([0xFE]) {
            assert!(!is_plain_jpeg(&jpeg(&[marker])), "{marker:02X}");
            assert!(
                !is_plain_jpeg(&jpeg(&[0xE0, 0xDB, marker])),
                "after others {marker:02X}"
            );
        }
    }

    #[test]
    fn a_cut_or_malformed_input_is_not_plain() {
        let whole = jpeg(&[0xE0, 0xDB]);
        // Up to the last byte of the header of the scan.
        let header = whole.len() - 3;
        assert!(is_plain_jpeg(&whole[..header]));
        for length in 0..header {
            assert!(!is_plain_jpeg(&whole[..length]), "cut at {length}");
        }
        let cases: &[&[u8]] = &[
            b"\x89PNG\r\n",
            &[0xFF, 0xD8, 0x00, 0xDA, 0x00, 0x02],
            &[0xFF, 0xD8, 0xFF, 0xD9],
            &[0xFF, 0xD8, 0xFF, 0x00, 0x00, 0x02],
            &[0xFF, 0xD8, 0xFF, 0xD8, 0x00, 0x02],
            &[0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x01, 0xFF, 0xDA, 0x00, 0x02],
            &[0xFF, 0xD8, 0xFF, 0xDB, 0xFF, 0xFF, 0xFF, 0xDA, 0x00, 0x02],
            &[0xFF, 0xD8, 0xFF, 0xFF, 0xFF],
        ];
        for case in cases {
            assert!(!is_plain_jpeg(case), "{case:02X?}");
        }
    }
}
