//! Rust-only file formats of an export (docs/LIGHTROOM-PLAN.md). Pure.

/// What a photo is exported as.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ExportFormat {
    #[default]
    Jpeg,
    Png8,
    /// 16 bits a channel: true ones for a RAW with sensor values, a crop and quarter turns only, else 8-bit levels.
    Png16,
    Tiff8,
    /// 16 bits a channel: true ones for a RAW with sensor values, a crop and quarter turns only, else 8-bit levels.
    Tiff16,
    /// A linear DNG of the sensor data of a RAW, demosaiced; exposure and white balance are values in it.
    Dng,
    /// A JPEG with a gain map for the highlights of a RAW developed from its sensor data.
    JpegHdr,
}

impl ExportFormat {
    pub const ALL: [Self; 7] = [
        Self::Jpeg,
        Self::Png8,
        Self::Png16,
        Self::Tiff8,
        Self::Tiff16,
        Self::Dng,
        Self::JpegHdr,
    ];

    /// The stable name used in menu ids.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png8 => "png8",
            Self::Png16 => "png16",
            Self::Tiff8 => "tiff8",
            Self::Tiff16 => "tiff16",
            Self::Dng => "dng",
            Self::JpegHdr => "jpeghdr",
        }
    }

    /// The format whose [`Self::key`] is `key`.
    #[must_use]
    pub fn parse(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|format| format.key() == key)
    }

    /// The extension of the file, without the dot.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Jpeg | Self::JpegHdr => "jpg",
            Self::Png8 | Self::Png16 => "png",
            Self::Tiff8 | Self::Tiff16 => "tif",
            Self::Dng => "dng",
        }
    }

    /// Whether the longest side applies.
    #[must_use]
    pub const fn takes_size(self) -> bool {
        !matches!(self, Self::Dng)
    }

    /// Whether a watermark can be drawn on it.
    #[must_use]
    pub const fn takes_mark(self) -> bool {
        !matches!(self, Self::Dng)
    }

    /// Whether the quality applies.
    #[must_use]
    pub const fn uses_quality(self) -> bool {
        matches!(self, Self::Jpeg | Self::JpegHdr)
    }

    /// Whether a channel of a PNG or TIFF takes 16 bits. A DNG, always of 16-bit samples, is not counted.
    #[must_use]
    pub const fn sixteen(self) -> bool {
        matches!(self, Self::Png16 | Self::Tiff16)
    }
}
