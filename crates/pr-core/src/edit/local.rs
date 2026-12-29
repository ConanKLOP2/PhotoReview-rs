//! Rust-only, no C# counterpart: the local adjustments of one photo (masks and round spots) and their stored form.
//!
//! The form is one compact JSON object, kept by [`local_store`](super::local_store):
//!
//! ```json
//! {"v": 3,
//!  "masks": [{"on": true, "invert": false, "tone": {"exposure": -50}, "shape":
//!    {"type": "linear", "from": [0, 0], "to": [0, 50000]}},
//!   {"on": true, "invert": false, "tone": {}, "shape":
//!    {"type": "radial", "center": [50000, 50000], "rx": 20000, "ry": 10000, "angle": 0, "feather": 50}},
//!   {"on": true, "invert": false, "tone": {}, "shape":
//!    {"type": "brush", "strokes": [{"radius": 1000, "hardness": 50, "flow": 100, "erase": false,
//!     "points": "10,20,5,-2"}]}}],
//!  "spots": [{"mode": "heal", "target": [1, 2], "source": [3, 4], "radius": 1000, "feather": 25, "opacity": 100}]}
//! ```
//!
//! A position ([`Point`]) is in 1/[`LOCALS_SCALE`] of the width and of the height of the upright source; a length is in
//! the same part of its long side. A stroke's `points` is one string: the first pair is the position, each further pair
//! the difference from the point before it. `masks`, `spots` and a zero tone value may be left out.
//!
//! `v` is the smallest version the content needs: 1 linear and radial masks, 2 spots, 3 brush, 4 a mask that changes
//! sharpness, noise or local contrast (`sharpness`, `noise`, `clarity` in its `tone`), 5 a mask with a `range` or
//! the shape `{"type": "all"}`, 6 a mask of the shape `picture` or a removal, 7 more than 64 spots, 8 a mask that changes
//! surface detail (`texture` in its `tone`), 9 a removal made for a camera profile (`camera_profile` in its `raw`), 10 a
//! removal made at a sensor rendering above 0 (`rendering`, `base` in its `raw`). A build reads nothing above
//! [`NEWEST_LOCALS_VERSION`], which rises only together with the code that draws the content. Another version, key or
//! type, or more than a limit, makes the whole object [`Unreadable`]: nothing is ever left out of it. A number out of
//! its range is clamped.
//!
//! A mask may have a `range`, which narrows it by the brightness or the colour of the photo (colours as
//! `[red, green, blue]`); the key is left out without one, and every field inside it is required:
//!
//! ```json
//! {"type": "luma", "invert": false, "from": 0, "to": 100, "soft_from": 10, "soft_to": 10}
//! {"type": "color", "invert": false, "tolerance": 30, "colors": [[200, 100, 50]]}
//! ```
//!
//! The pictures of an edit stay in [`blob_store`](super::blob_store); only their keys are here. A `picture` shape names
//! its mask, a removal its patch. `area` is the rectangle of the patch as two positions; `raw` (the sensor values the
//! patch was made for) is left out for a photo that is not developed from sensor data. `of` is the fingerprint of the
//! photo the patch was made from (hash and length) and `noise` the denoised picture and its strength that showed then;
//! each is left out without one.
//!
//! ```json
//! {"type": "picture", "blob": "<64 hex>", "origin": "sky", "model": "name", "version": "1", "frame": [6000, 4000]}
//! {"v": 6, "removals": [{"on": true, "strokes": [], "patch": "<64 hex>", "area": [[0, 0], [100, 100]],
//!  "opacity": 100, "feather": 0,
//!  "raw": {"source": 1, "exposure": 0, "temperature": 0, "tint": 0, "recovery": 0, "profile": 0},
//!  "of": ["<64 hex>", 123456], "noise": ["<64 hex>", 60]}]}
//! ```

use std::fmt::{self, Write as _};
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::blob_store::{Blob, BlobKey, BlobKind};
use super::recipe::{AI_NOISE_STRENGTH_MAX, EXPOSURE_LIMIT, RawRecipe, SLIDER_LIMIT};
use super::store::{Fingerprint, hex, unhex};

/// The newest version of the stored form this build draws, so reads and writes.
pub const NEWEST_LOCALS_VERSION: u32 = 10;
const VERSION_SPOTS: u32 = 2;
const VERSION_BRUSH: u32 = 3;
const VERSION_DETAIL: u32 = 4;
const VERSION_RANGE: u32 = 5;
const VERSION_PICTURES: u32 = 6;
const VERSION_MANY_SPOTS: u32 = 7;
const VERSION_MASK_TEXTURE: u32 = 8;
const VERSION_CAMERA_PROFILE: u32 = 9;
/// A removal whose sensor values have a rendering.
const VERSION_RAW_RENDERING: u32 = 10;
/// Most spots a form below [`VERSION_MANY_SPOTS`] holds.
const FEW_SPOTS: usize = 64;

/// Largest stored form.
pub const MAX_LOCALS_BYTES: usize = 256 * 1024;
/// Most masks of one photo.
pub const MAX_MASKS: usize = 8;
/// Most spots of one photo.
pub const MAX_SPOTS: usize = 256;
/// Most removals of one photo.
pub const MAX_REMOVALS: usize = 16;
/// Longest id or version of a model, in bytes.
pub const MAX_MODEL_NAME: usize = 64;
/// Most brush points of one photo, over all masks, removals and strokes.
pub const MAX_BRUSH_POINTS: usize = 8000;
/// Most sampled colours of one colour range.
pub const MAX_RANGE_COLORS: usize = 5;
/// The largest value of a luma range (brightness, softness) and of the tolerance of a colour range; the smallest is 0.
pub const RANGE_VALUE_MAX: i32 = 100;

/// A coordinate of this value is the full width or height; a length of this value is the long side.
pub const LOCALS_SCALE: i32 = 100_000;
/// Smallest coordinate: a position may lie one width or height outside the photo.
pub const POINT_MIN: i32 = -LOCALS_SCALE;
/// Largest coordinate.
pub const POINT_MAX: i32 = 2 * LOCALS_SCALE;
/// Largest radius of a radial mask; the smallest is 1.
pub const MASK_RADIUS_MAX: i32 = 3 * LOCALS_SCALE;
/// The angle of a radial mask, in hundredths of a degree, either way.
pub const MASK_ANGLE_LIMIT: i32 = 18_000;
/// Widest feather of a mask or a spot, in percent.
pub const LOCAL_FEATHER_MAX: i32 = 100;
pub const BRUSH_RADIUS_MIN: i32 = 100;
pub const BRUSH_RADIUS_MAX: i32 = 25_000;
pub const SPOT_RADIUS_MIN: i32 = 200;
pub const SPOT_RADIUS_MAX: i32 = 3_000;

const V: &str = "v";
const MASKS: &str = "masks";
const SPOTS: &str = "spots";
const REMOVALS: &str = "removals";
const PICTURE: &str = "picture";
const BLOB: &str = "blob";
const ORIGIN: &str = "origin";
const SUBJECT: &str = "subject";
const SKY: &str = "sky";
const MODEL: &str = "model";
const MODEL_VERSION: &str = "version";
const FRAME: &str = "frame";
const PATCH: &str = "patch";
const AREA: &str = "area";
const RAW: &str = "raw";
const OF: &str = "of";
const NOISE: &str = "noise";
const RAW_KEYS: [&str; 6] = ["source", "exposure", "temperature", "tint", "recovery", "profile"];
/// Of the sensor values of a removal, written only when there is one.
const CAMERA_PROFILE: &str = "camera_profile";
/// Of the sensor values of a removal, written only when the rendering is not the plain one.
const RENDERING: &str = "rendering";
const BASE_EXPOSURE: &str = "base";
const ON: &str = "on";
const INVERT: &str = "invert";
const SHAPE: &str = "shape";
const TONE: &str = "tone";
const TYPE: &str = "type";
const LINEAR: &str = "linear";
const RADIAL: &str = "radial";
const BRUSH: &str = "brush";
const ALL: &str = "all";
const RANGE: &str = "range";
const LUMA: &str = "luma";
const COLOR: &str = "color";
const SOFT_FROM: &str = "soft_from";
const SOFT_TO: &str = "soft_to";
const TOLERANCE: &str = "tolerance";
const COLORS: &str = "colors";
const FROM: &str = "from";
const TO: &str = "to";
const CENTER: &str = "center";
const RX: &str = "rx";
const RY: &str = "ry";
const ANGLE: &str = "angle";
const FEATHER: &str = "feather";
const STROKES: &str = "strokes";
const RADIUS: &str = "radius";
const HARDNESS: &str = "hardness";
const FLOW: &str = "flow";
const ERASE: &str = "erase";
const POINTS: &str = "points";
const MODE: &str = "mode";
const HEAL: &str = "heal";
const CLONE: &str = "clone";
const TARGET: &str = "target";
const SOURCE: &str = "source";
const OPACITY: &str = "opacity";
const TONE_KEYS: [&str; 13] = [
    "exposure",
    "temperature",
    "tint",
    "contrast",
    "highlights",
    "shadows",
    "whites",
    "blacks",
    "saturation",
    "sharpness",
    "noise",
    "clarity",
    "texture",
];

/// A position on the upright source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

/// One brush stroke.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Stroke {
    /// [`BRUSH_RADIUS_MIN`]`..=`[`BRUSH_RADIUS_MAX`].
    pub radius: i32,
    /// `0..=100`.
    pub hardness: i32,
    /// `1..=100`.
    pub flow: i32,
    pub erase: bool,
    /// At least one.
    pub points: Vec<Point>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Shape {
    /// Full at `from`, nothing at `to`.
    Linear { from: Point, to: Point },
    /// An ellipse, full in its middle.
    Radial {
        center: Point,
        /// `1..=`[`MASK_RADIUS_MAX`], as is `ry`.
        rx: i32,
        ry: i32,
        /// Hundredths of a degree, [`MASK_ANGLE_LIMIT`] either way.
        angle: i32,
        /// `0..=`[`LOCAL_FEATHER_MAX`].
        feather: i32,
    },
    /// Strokes in the order they were painted.
    Brush { strokes: Vec<Arc<Stroke>> },
    /// The whole photo.
    All,
    /// A mask picture made by a model.
    Picture(Picture),
}

/// What a mask picture shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PictureOrigin {
    Subject,
    Sky,
}

/// The mask of a [`Shape::Picture`]. Two are equal when everything but the loaded pixels is.
#[derive(Clone)]
pub struct Picture {
    pub key: BlobKey,
    pub origin: PictureOrigin,
    /// Id of the model that made it; `1..=`[`MAX_MODEL_NAME`] bytes, as is `version`.
    pub model: String,
    pub version: String,
    /// Width and height of the source frame it was made from, each at least 1.
    pub frame: (u32, u32),
    /// The content of `key`; `None` until [`LocalStore::get_with`](super::local_store::LocalStore::get_with) loads it.
    pub pixels: Option<Arc<Blob>>,
}

impl PartialEq for Picture {
    fn eq(&self, other: &Self) -> bool {
        (self.key, self.origin, &self.model, &self.version, self.frame)
            == (other.key, other.origin, &other.model, &other.version, other.frame)
    }
}

impl Eq for Picture {}

impl Hash for Picture {
    /// What [`PartialEq`] compares: not the pixels.
    fn hash<H: Hasher>(&self, state: &mut H) {
        let Self {
            key,
            origin,
            model,
            version,
            frame,
            pixels: _,
        } = self;
        (key, origin, model, version, frame).hash(state);
    }
}

impl fmt::Debug for Picture {
    /// Without the pixels: the text of a shape is hashed and logged.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Picture")
            .field("key", &self.key)
            .field("origin", &self.origin)
            .field("model", &self.model)
            .field("version", &self.version)
            .field("frame", &self.frame)
            .finish_non_exhaustive()
    }
}

/// What a patch was made from, beside the sensor values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RemovalMade {
    /// The picture in the file; `None`: not known, so the patch is taken to fit. TIFF-like files (most RAW ones) are
    /// hashed whole, so another program that writes metadata into one makes the patch count as another picture's.
    pub of: Option<Fingerprint>,
    /// The denoised picture that showed, and its strength (`1..=100`); `None`: no noise reduction showed.
    pub noise: Option<(BlobKey, u8)>,
}

/// One removed object: the patch that covers what was painted over. Two are equal when everything but the loaded pixels
/// is.
#[derive(Clone)]
pub struct Removal {
    pub on: bool,
    /// What was painted, in the order it was.
    pub strokes: Vec<Arc<Stroke>>,
    pub patch: BlobKey,
    /// The content of `patch`, as [`Picture::pixels`]. `None` also when the patch was made from another picture
    /// ([`Locals::for_picture`]): it is then kept but not drawn.
    pub pixels: Option<Arc<Blob>>,
    /// Top left and bottom right of the patch; the second is not left of or above the first.
    pub area: (Point, Point),
    /// `1..=100`.
    pub opacity: i32,
    /// `0..=`[`LOCAL_FEATHER_MAX`].
    pub feather: i32,
    /// The sensor values of the photo the patch was made from.
    pub raw: RawRecipe,
    pub made: RemovalMade,
}

impl PartialEq for Removal {
    fn eq(&self, other: &Self) -> bool {
        (self.on, &self.strokes, self.patch, self.area) == (other.on, &other.strokes, other.patch, other.area)
            && (self.opacity, self.feather, self.raw, self.made)
                == (other.opacity, other.feather, other.raw, other.made)
    }
}

impl Eq for Removal {}

impl fmt::Debug for Removal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Removal")
            .field("on", &self.on)
            .field("strokes", &self.strokes)
            .field("patch", &self.patch)
            .field("area", &self.area)
            .field("opacity", &self.opacity)
            .field("feather", &self.feather)
            .field("raw", &self.raw)
            .field("made", &self.made)
            .finish_non_exhaustive()
    }
}

/// What narrows a mask by the photo itself.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Range {
    pub invert: bool,
    pub kind: RangeKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum RangeKind {
    /// By brightness; all four are `0..=`[`RANGE_VALUE_MAX`].
    Luma {
        from: i32,
        /// Not below `from`.
        to: i32,
        /// Width of the soft edge below `from`.
        soft_from: i32,
        /// Width of the soft edge above `to`.
        soft_to: i32,
    },
    /// By likeness to sampled colours.
    Color {
        /// `0..=`[`RANGE_VALUE_MAX`].
        tolerance: i32,
        /// Red, green, blue; at most [`MAX_RANGE_COLORS`]. Without one the weight is 0.
        colors: Vec<[u8; 3]>,
    },
}

impl RangeKind {
    /// The luma range a new mask starts with: every brightness.
    pub fn default_luma() -> Self {
        Self::Luma {
            from: 0,
            to: RANGE_VALUE_MAX,
            soft_from: 10,
            soft_to: 10,
        }
    }

    /// The colour range a new mask starts with: no colour sampled yet.
    pub fn default_color() -> Self {
        Self::Color {
            tolerance: 30,
            colors: Vec::new(),
        }
    }
}

/// The values a mask applies; all zero changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaskTone {
    /// Hundredths of an EV, [`EXPOSURE_LIMIT`] either way. The others have [`SLIDER_LIMIT`].
    pub exposure: i32,
    pub temperature: i32,
    pub tint: i32,
    pub contrast: i32,
    pub highlights: i32,
    pub shadows: i32,
    pub whites: i32,
    pub blacks: i32,
    pub saturation: i32,
    /// Added to the sharpening amount of the whole photo; [`SLIDER_LIMIT`] either way, as are the two below.
    pub sharpness: i32,
    /// Added to the luminance noise reduction.
    pub noise: i32,
    /// Added to the local contrast.
    pub clarity: i32,
    /// Added to the surface detail.
    pub texture: i32,
}

impl MaskTone {
    /// In the order of [`TONE_KEYS`].
    fn values(self) -> [i32; 13] {
        [
            self.exposure,
            self.temperature,
            self.tint,
            self.contrast,
            self.highlights,
            self.shadows,
            self.whites,
            self.blacks,
            self.saturation,
            self.sharpness,
            self.noise,
            self.clarity,
            self.texture,
        ]
    }

    /// From values in the order of [`TONE_KEYS`], each clamped to its range.
    fn from_values(values: [i32; 13]) -> Self {
        let [
            exposure,
            temperature,
            tint,
            contrast,
            highlights,
            shadows,
            whites,
            blacks,
            saturation,
            sharpness,
            noise,
            clarity,
            texture,
        ] = values;
        let share = |value: i32| value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        Self {
            exposure: exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            temperature: share(temperature),
            tint: share(tint),
            contrast: share(contrast),
            highlights: share(highlights),
            shadows: share(shadows),
            whites: share(whites),
            blacks: share(blacks),
            saturation: share(saturation),
            sharpness: share(sharpness),
            noise: share(noise),
            clarity: share(clarity),
            texture: share(texture),
        }
    }

    /// Changes what the neighbours of a pixel decide: sharpness, noise or local contrast.
    fn has_detail(self) -> bool {
        self.sharpness != 0 || self.noise != 0 || self.clarity != 0
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mask {
    pub on: bool,
    pub invert: bool,
    pub shape: Shape,
    pub range: Option<Range>,
    pub tone: MaskTone,
}

/// How a spot takes the source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpotMode {
    #[default]
    Heal,
    Clone,
}

/// One round spot: the disc at `source` covers the disc at `target`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spot {
    pub mode: SpotMode,
    pub target: Point,
    pub source: Point,
    /// [`SPOT_RADIUS_MIN`]`..=`[`SPOT_RADIUS_MAX`].
    pub radius: i32,
    /// `0..=`[`LOCAL_FEATHER_MAX`].
    pub feather: i32,
    /// `1..=100`.
    pub opacity: i32,
}

/// The local adjustments of one photo, in the order they are applied.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Locals {
    pub masks: Vec<Arc<Mask>>,
    pub spots: Vec<Spot>,
    pub removals: Vec<Arc<Removal>>,
}

/// The stored form is damaged, holds something this build does not know, or exceeds a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

impl fmt::Display for Unreadable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the local adjustments are damaged or from a newer version")
    }
}

impl std::error::Error for Unreadable {}

/// Why [`Locals`] have no stored form; nothing is trimmed to make one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EncodeError {
    TooManyMasks,
    TooManySpots,
    TooManyRemovals,
    TooManyPoints,
    /// A model id or version that is empty or longer than [`MAX_MODEL_NAME`].
    BadModelName,
    /// A stroke without a point.
    EmptyStroke,
    /// More than [`MAX_RANGE_COLORS`] in one mask.
    TooManyColors,
    /// More than [`MAX_LOCALS_BYTES`].
    TooLarge,
    /// The content needs this version, which the build does not draw.
    Unsupported(u32),
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyMasks => write!(f, "more than {MAX_MASKS} masks"),
            Self::TooManySpots => write!(f, "more than {MAX_SPOTS} spots"),
            Self::TooManyRemovals => write!(f, "more than {MAX_REMOVALS} removals"),
            Self::BadModelName => f.write_str("the name of a model cannot be stored"),
            Self::TooManyPoints => write!(f, "more than {MAX_BRUSH_POINTS} brush points"),
            Self::EmptyStroke => f.write_str("a brush stroke has no points"),
            Self::TooManyColors => write!(f, "more than {MAX_RANGE_COLORS} colours in a colour range"),
            Self::TooLarge => f.write_str("the local adjustments are too large to store"),
            Self::Unsupported(version) => write!(f, "this build cannot store version {version} local adjustments"),
        }
    }
}

impl std::error::Error for EncodeError {}

impl Locals {
    /// These adjustments as `picture` may show them: a removal whose patch was made from another picture keeps its
    /// place and values and loses its pixels, so that nothing of that picture is drawn or exported.
    #[must_use]
    pub fn for_picture(self: Arc<Self>, picture: Fingerprint) -> Arc<Self> {
        let other =
            |removal: &Arc<Removal>| removal.pixels.is_some() && removal.made.of.is_some_and(|of| of != picture);
        if !self.removals.iter().any(other) {
            return self;
        }
        let mut locals = Self::clone(&self);
        for removal in &mut locals.removals {
            if other(removal) {
                Arc::make_mut(removal).pixels = None;
            }
        }
        Arc::new(locals)
    }

    pub fn is_empty(&self) -> bool {
        self.masks.is_empty() && self.spots.is_empty() && self.removals.is_empty()
    }

    /// The pictures of [`blob_store`](super::blob_store) the content names: their kind, key and pixels when loaded.
    pub fn blobs(&self) -> impl Iterator<Item = (BlobKind, BlobKey, Option<&Blob>)> {
        let masks = self.masks.iter().filter_map(|mask| match &mask.shape {
            Shape::Picture(picture) => Some((BlobKind::Mask, picture.key, picture.pixels.as_deref())),
            Shape::Linear { .. } | Shape::Radial { .. } | Shape::Brush { .. } | Shape::All => None,
        });
        let patches = self
            .removals
            .iter()
            .map(|removal| (BlobKind::Patch, removal.patch, removal.pixels.as_deref()));
        masks.chain(patches)
    }

    /// The smallest version that can hold the content.
    pub fn needed_version(&self) -> u32 {
        if self.removals.iter().any(|removal| removal.raw.clamped().rendering > 0) {
            VERSION_RAW_RENDERING
        } else if self
            .removals
            .iter()
            .any(|removal| removal.raw.clamped().camera_profile.is_some())
        {
            VERSION_CAMERA_PROFILE
        } else if self.masks.iter().any(|mask| mask.tone.texture != 0) {
            VERSION_MASK_TEXTURE
        } else if self.spots.len() > FEW_SPOTS {
            VERSION_MANY_SPOTS
        } else if !self.removals.is_empty() || self.masks.iter().any(|mask| matches!(mask.shape, Shape::Picture(_))) {
            VERSION_PICTURES
        } else if self
            .masks
            .iter()
            .any(|mask| mask.range.is_some() || matches!(mask.shape, Shape::All))
        {
            VERSION_RANGE
        } else if self.masks.iter().any(|mask| mask.tone.has_detail()) {
            VERSION_DETAIL
        } else if self.masks.iter().any(|mask| matches!(mask.shape, Shape::Brush { .. })) {
            VERSION_BRUSH
        } else if self.spots.is_empty() {
            1
        } else {
            VERSION_SPOTS
        }
    }

    /// The stored form, with every number inside its range.
    pub fn encode(&self) -> Result<String, EncodeError> {
        self.encode_for(NEWEST_LOCALS_VERSION)
    }

    /// [`Self::encode`] for a build that draws versions up to `newest`.
    pub fn encode_for(&self, newest: u32) -> Result<String, EncodeError> {
        if self.masks.len() > MAX_MASKS {
            return Err(EncodeError::TooManyMasks);
        }
        if self.spots.len() > MAX_SPOTS {
            return Err(EncodeError::TooManySpots);
        }
        if self.removals.len() > MAX_REMOVALS {
            return Err(EncodeError::TooManyRemovals);
        }
        let mut points: usize = 0;
        for stroke in self.strokes() {
            if stroke.points.is_empty() {
                return Err(EncodeError::EmptyStroke);
            }
            points = points.saturating_add(stroke.points.len());
        }
        if points > MAX_BRUSH_POINTS {
            return Err(EncodeError::TooManyPoints);
        }
        let too_many_colors = |mask: &Arc<Mask>| {
            matches!(
                &mask.range,
                Some(Range { kind: RangeKind::Color { colors, .. }, .. }) if colors.len() > MAX_RANGE_COLORS
            )
        };
        if self.masks.iter().any(too_many_colors) {
            return Err(EncodeError::TooManyColors);
        }
        let bad_name = |mask: &Arc<Mask>| {
            matches!(&mask.shape, Shape::Picture(picture)
                if !is_model_name(&picture.model) || !is_model_name(&picture.version))
        };
        if self.masks.iter().any(bad_name) {
            return Err(EncodeError::BadModelName);
        }
        let version = self.needed_version();
        if version > newest {
            return Err(EncodeError::Unsupported(version));
        }
        let mut fields = Map::new();
        fields.insert(V.into(), version.into());
        if !self.masks.is_empty() {
            let masks = self.masks.iter().map(|mask| write_mask(mask)).collect();
            fields.insert(MASKS.into(), Value::Array(masks));
        }
        if !self.spots.is_empty() {
            let spots = self.spots.iter().map(write_spot).collect();
            fields.insert(SPOTS.into(), Value::Array(spots));
        }
        if !self.removals.is_empty() {
            let removals = self.removals.iter().map(|removal| write_removal(removal)).collect();
            fields.insert(REMOVALS.into(), Value::Array(removals));
        }
        let text = Value::Object(fields).to_string();
        if text.len() > MAX_LOCALS_BYTES {
            return Err(EncodeError::TooLarge);
        }
        Ok(text)
    }

    /// Every brush stroke, of the masks and of the removals.
    pub fn strokes(&self) -> impl Iterator<Item = &Arc<Stroke>> {
        let masks = self.masks.iter().filter_map(|mask| match &mask.shape {
            Shape::Brush { strokes } => Some(strokes),
            Shape::Linear { .. } | Shape::Radial { .. } | Shape::All | Shape::Picture(_) => None,
        });
        masks
            .chain(self.removals.iter().map(|removal| &removal.strokes))
            .flatten()
    }

    /// The content of a stored form.
    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        Self::decode_for(bytes, NEWEST_LOCALS_VERSION)
    }

    /// [`Self::decode`] for a build that draws versions up to `newest`.
    pub fn decode_for(bytes: &[u8], newest: u32) -> Result<Self, Unreadable> {
        if bytes.len() > MAX_LOCALS_BYTES {
            return Err(Unreadable);
        }
        let value: Value = serde_json::from_slice(bytes).map_err(|_| Unreadable)?;
        read_locals(&value, newest).ok_or(Unreadable)
    }
}

fn is_model_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_MODEL_NAME
}

fn write_point(point: Point) -> Value {
    json!([point.x.clamp(POINT_MIN, POINT_MAX), point.y.clamp(POINT_MIN, POINT_MAX)])
}

fn write_stroke(stroke: &Stroke) -> Value {
    let mut points = String::new();
    let mut before = Point::default();
    for point in &stroke.points {
        let x = point.x.clamp(POINT_MIN, POINT_MAX);
        let y = point.y.clamp(POINT_MIN, POINT_MAX);
        if !points.is_empty() {
            points.push(',');
        }
        // Writing into a String cannot fail; both ends are clamped, so the differences fit.
        let _ = write!(points, "{},{}", x.saturating_sub(before.x), y.saturating_sub(before.y));
        before = Point { x, y };
    }
    json!({
        RADIUS: stroke.radius.clamp(BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX),
        HARDNESS: stroke.hardness.clamp(0, 100),
        FLOW: stroke.flow.clamp(1, 100),
        ERASE: stroke.erase,
        POINTS: points,
    })
}

fn write_shape(shape: &Shape) -> Value {
    match shape {
        Shape::Linear { from, to } => json!({TYPE: LINEAR, FROM: write_point(*from), TO: write_point(*to)}),
        Shape::Radial {
            center,
            rx,
            ry,
            angle,
            feather,
        } => json!({
            TYPE: RADIAL,
            CENTER: write_point(*center),
            RX: (*rx).clamp(1, MASK_RADIUS_MAX),
            RY: (*ry).clamp(1, MASK_RADIUS_MAX),
            ANGLE: (*angle).clamp(-MASK_ANGLE_LIMIT, MASK_ANGLE_LIMIT),
            FEATHER: (*feather).clamp(0, LOCAL_FEATHER_MAX),
        }),
        Shape::Brush { strokes } => {
            let strokes: Vec<Value> = strokes.iter().map(|stroke| write_stroke(stroke)).collect();
            json!({TYPE: BRUSH, STROKES: strokes})
        }
        Shape::All => json!({TYPE: ALL}),
        Shape::Picture(picture) => json!({
            TYPE: PICTURE,
            BLOB: picture.key.to_hex(),
            ORIGIN: match picture.origin {
                PictureOrigin::Subject => SUBJECT,
                PictureOrigin::Sky => SKY,
            },
            MODEL: picture.model,
            MODEL_VERSION: picture.version,
            FRAME: [picture.frame.0.max(1), picture.frame.1.max(1)],
        }),
    }
}

fn write_removal(removal: &Removal) -> Value {
    let strokes: Vec<Value> = removal.strokes.iter().map(|stroke| write_stroke(stroke)).collect();
    let (from, to) = removal.area;
    let to = Point {
        x: to.x.max(from.x),
        y: to.y.max(from.y),
    };
    let mut value = json!({
        ON: removal.on,
        STROKES: strokes,
        PATCH: removal.patch.to_hex(),
        AREA: [write_point(from), write_point(to)],
        OPACITY: removal.opacity.clamp(1, 100),
        FEATHER: removal.feather.clamp(0, LOCAL_FEATHER_MAX),
    });
    let raw = removal.raw.clamped();
    if raw != RawRecipe::default() {
        let values = [
            raw.source,
            raw.exposure,
            raw.temperature,
            raw.tint,
            raw.recovery,
            raw.profile,
        ];
        let fields: Map<String, Value> = RAW_KEYS
            .iter()
            .zip(values)
            .map(|(key, value)| ((*key).to_owned(), value.into()))
            .collect();
        let mut fields = fields;
        if let Some(key) = raw.camera_profile {
            fields.insert(CAMERA_PROFILE.to_owned(), key.to_hex().into());
        }
        if raw.rendering > 0 {
            fields.insert(RENDERING.to_owned(), raw.rendering.into());
        }
        if let Some(base) = raw.base_exposure {
            fields.insert(BASE_EXPOSURE.to_owned(), base.into());
        }
        value[RAW] = Value::Object(fields);
    }
    if let Some(of) = removal.made.of {
        value[OF] = json!([hex(&of.hash), of.length]);
    }
    if let Some((base, strength)) = removal.made.noise {
        value[NOISE] = json!([base.to_hex(), strength.min(AI_NOISE_STRENGTH_MAX)]);
    }
    value
}

fn write_range(range: &Range) -> Value {
    let share = |value: i32| value.clamp(0, RANGE_VALUE_MAX);
    match &range.kind {
        RangeKind::Luma {
            from,
            to,
            soft_from,
            soft_to,
        } => json!({
            TYPE: LUMA,
            INVERT: range.invert,
            FROM: share(*from),
            TO: share(*to).max(share(*from)),
            SOFT_FROM: share(*soft_from),
            SOFT_TO: share(*soft_to),
        }),
        RangeKind::Color { tolerance, colors } => json!({
            TYPE: COLOR,
            INVERT: range.invert,
            TOLERANCE: share(*tolerance),
            COLORS: colors,
        }),
    }
}

fn write_mask(mask: &Mask) -> Value {
    let tone: Map<String, Value> = TONE_KEYS
        .iter()
        .zip(MaskTone::from_values(mask.tone.values()).values())
        .filter(|(_, value)| *value != 0)
        .map(|(key, value)| ((*key).to_owned(), value.into()))
        .collect();
    let mut value = json!({ON: mask.on, INVERT: mask.invert, SHAPE: write_shape(&mask.shape), TONE: tone});
    if let Some(range) = &mask.range {
        value[RANGE] = write_range(range);
    }
    value
}

fn write_spot(spot: &Spot) -> Value {
    json!({
        MODE: match spot.mode {
            SpotMode::Heal => HEAL,
            SpotMode::Clone => CLONE,
        },
        TARGET: write_point(spot.target),
        SOURCE: write_point(spot.source),
        RADIUS: spot.radius.clamp(SPOT_RADIUS_MIN, SPOT_RADIUS_MAX),
        FEATHER: spot.feather.clamp(0, LOCAL_FEATHER_MAX),
        OPACITY: spot.opacity.clamp(1, 100),
    })
}

/// `value` as an object without a key outside `keys`.
fn object<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Map<String, Value>> {
    let fields = value.as_object()?;
    fields.keys().all(|key| keys.contains(&key.as_str())).then_some(fields)
}

/// The list at `key`, empty when absent; `None` when it is something else or longer than `limit`.
fn list<'a>(fields: &'a Map<String, Value>, key: &str, limit: usize) -> Option<&'a [Value]> {
    match fields.get(key) {
        None => Some(&[]),
        Some(value) => value.as_array().filter(|items| items.len() <= limit).map(Vec::as_slice),
    }
}

/// An integer, clamped to `min..=max`.
fn number(value: &Value, min: i32, max: i32) -> Option<i32> {
    let number = value
        .as_i64()
        .or_else(|| value.as_u64().map(|_| i64::MAX))?
        .clamp(i64::from(min), i64::from(max));
    i32::try_from(number).ok()
}

fn integer(fields: &Map<String, Value>, key: &str, min: i32, max: i32) -> Option<i32> {
    number(fields.get(key)?, min, max)
}

fn flag(fields: &Map<String, Value>, key: &str) -> Option<bool> {
    fields.get(key)?.as_bool()
}

fn read_point(value: &Value) -> Option<Point> {
    let [x, y] = value.as_array()?.as_slice() else {
        return None;
    };
    Some(Point {
        x: number(x, POINT_MIN, POINT_MAX)?,
        y: number(y, POINT_MIN, POINT_MAX)?,
    })
}

fn point(fields: &Map<String, Value>, key: &str) -> Option<Point> {
    read_point(fields.get(key)?)
}

/// The points of a stroke; `budget` is how many the photo may still have.
fn read_points(text: &str, budget: &mut usize) -> Option<Vec<Point>> {
    let mut parts = text.split(',');
    let mut points = Vec::new();
    let mut at = Point::default();
    let moved = |from: i32, difference: i64| {
        let to = i64::from(from)
            .saturating_add(difference)
            .clamp(i64::from(POINT_MIN), i64::from(POINT_MAX));
        i32::try_from(to).ok()
    };
    while let Some(x) = parts.next() {
        *budget = budget.checked_sub(1)?;
        let x: i64 = x.parse().ok()?;
        let y: i64 = parts.next()?.parse().ok()?;
        at = Point {
            x: moved(at.x, x)?,
            y: moved(at.y, y)?,
        };
        points.push(at);
    }
    Some(points)
}

fn read_stroke(value: &Value, budget: &mut usize) -> Option<Stroke> {
    let fields = object(value, &[RADIUS, HARDNESS, FLOW, ERASE, POINTS])?;
    Some(Stroke {
        radius: integer(fields, RADIUS, BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX)?,
        hardness: integer(fields, HARDNESS, 0, 100)?,
        flow: integer(fields, FLOW, 1, 100)?,
        erase: flag(fields, ERASE)?,
        // An empty string is one part that is no number.
        points: read_points(fields.get(POINTS)?.as_str()?, budget)?,
    })
}

/// The required strokes of `fields`.
fn read_strokes(fields: &Map<String, Value>, budget: &mut usize) -> Option<Vec<Arc<Stroke>>> {
    fields
        .get(STROKES)?
        .as_array()?
        .iter()
        .map(|stroke| read_stroke(stroke, budget).map(Arc::new))
        .collect()
}

fn read_blob_key(fields: &Map<String, Value>, key: &str) -> Option<BlobKey> {
    BlobKey::parse(fields.get(key)?.as_str()?)
}

fn read_model_name(fields: &Map<String, Value>, key: &str) -> Option<String> {
    let name = fields.get(key)?.as_str()?;
    is_model_name(name).then(|| name.to_owned())
}

fn read_picture(value: &Value) -> Option<Picture> {
    let fields = object(value, &[TYPE, BLOB, ORIGIN, MODEL, MODEL_VERSION, FRAME])?;
    let [width, height] = fields.get(FRAME)?.as_array()?.as_slice() else {
        return None;
    };
    let side = |value: &Value| u32::try_from(number(value, 1, i32::MAX)?).ok();
    Some(Picture {
        key: read_blob_key(fields, BLOB)?,
        origin: match fields.get(ORIGIN)?.as_str()? {
            SUBJECT => PictureOrigin::Subject,
            SKY => PictureOrigin::Sky,
            _ => return None,
        },
        model: read_model_name(fields, MODEL)?,
        version: read_model_name(fields, MODEL_VERSION)?,
        frame: (side(width)?, side(height)?),
        pixels: None,
    })
}

fn read_raw(value: &Value) -> Option<RawRecipe> {
    let allowed: Vec<&str> = RAW_KEYS
        .iter()
        .copied()
        .chain([CAMERA_PROFILE, RENDERING, BASE_EXPOSURE])
        .collect();
    let fields = object(value, &allowed)?;
    let camera_profile = match fields.get(CAMERA_PROFILE) {
        None => None,
        Some(_) => Some(read_blob_key(fields, CAMERA_PROFILE)?),
    };
    let optional = |key: &str| match fields.get(key) {
        None => Some(None),
        Some(_) => integer(fields, key, i32::MIN, i32::MAX).map(Some),
    };
    let rendering = optional(RENDERING)?.unwrap_or(0);
    let base_exposure = optional(BASE_EXPOSURE)?;
    let mut values = [0; 6];
    for (value, key) in values.iter_mut().zip(RAW_KEYS) {
        *value = integer(fields, key, i32::MIN, i32::MAX)?;
    }
    let [source, exposure, temperature, tint, recovery, profile] = values;
    Some(
        RawRecipe {
            source,
            exposure,
            temperature,
            tint,
            recovery,
            profile,
            camera_profile,
            rendering,
            base_exposure,
        }
        .clamped(),
    )
}

fn read_of(value: &Value) -> Option<Fingerprint> {
    let [hash, length] = value.as_array()?.as_slice() else {
        return None;
    };
    Some(Fingerprint {
        hash: unhex(hash.as_str()?)?,
        length: length.as_u64()?,
    })
}

fn read_noise(value: &Value) -> Option<(BlobKey, u8)> {
    let [base, strength] = value.as_array()?.as_slice() else {
        return None;
    };
    let strength = u8::try_from(strength.as_u64()?).ok()?;
    Some((BlobKey::parse(base.as_str()?)?, strength.min(AI_NOISE_STRENGTH_MAX)))
}

fn read_removal(value: &Value, budget: &mut usize) -> Option<Removal> {
    let fields = object(value, &[ON, STROKES, PATCH, AREA, OPACITY, FEATHER, RAW, OF, NOISE])?;
    let [from, to] = fields.get(AREA)?.as_array()?.as_slice() else {
        return None;
    };
    let (from, to) = (read_point(from)?, read_point(to)?);
    Some(Removal {
        on: flag(fields, ON)?,
        strokes: read_strokes(fields, budget)?,
        patch: read_blob_key(fields, PATCH)?,
        pixels: None,
        area: (
            from,
            Point {
                x: to.x.max(from.x),
                y: to.y.max(from.y),
            },
        ),
        opacity: integer(fields, OPACITY, 1, 100)?,
        feather: integer(fields, FEATHER, 0, LOCAL_FEATHER_MAX)?,
        raw: match fields.get(RAW) {
            None => RawRecipe::default(),
            Some(value) => read_raw(value)?,
        },
        made: RemovalMade {
            of: match fields.get(OF) {
                None => None,
                Some(value) => Some(read_of(value)?),
            },
            noise: match fields.get(NOISE) {
                None => None,
                Some(value) => Some(read_noise(value)?),
            },
        },
    })
}

fn read_shape(value: &Value, budget: &mut usize) -> Option<Shape> {
    match value.get(TYPE)?.as_str()? {
        LINEAR => {
            let fields = object(value, &[TYPE, FROM, TO])?;
            Some(Shape::Linear {
                from: point(fields, FROM)?,
                to: point(fields, TO)?,
            })
        }
        RADIAL => {
            let fields = object(value, &[TYPE, CENTER, RX, RY, ANGLE, FEATHER])?;
            Some(Shape::Radial {
                center: point(fields, CENTER)?,
                rx: integer(fields, RX, 1, MASK_RADIUS_MAX)?,
                ry: integer(fields, RY, 1, MASK_RADIUS_MAX)?,
                angle: integer(fields, ANGLE, -MASK_ANGLE_LIMIT, MASK_ANGLE_LIMIT)?,
                feather: integer(fields, FEATHER, 0, LOCAL_FEATHER_MAX)?,
            })
        }
        BRUSH => {
            let fields = object(value, &[TYPE, STROKES])?;
            Some(Shape::Brush {
                strokes: read_strokes(fields, budget)?,
            })
        }
        PICTURE => read_picture(value).map(Shape::Picture),
        ALL => {
            object(value, &[TYPE])?;
            Some(Shape::All)
        }
        _ => None,
    }
}

fn read_color(value: &Value) -> Option<[u8; 3]> {
    let [red, green, blue] = value.as_array()?.as_slice() else {
        return None;
    };
    let channel = |value: &Value| u8::try_from(number(value, 0, i32::from(u8::MAX))?).ok();
    Some([channel(red)?, channel(green)?, channel(blue)?])
}

fn read_range(value: &Value) -> Option<Range> {
    match value.get(TYPE)?.as_str()? {
        LUMA => {
            let fields = object(value, &[TYPE, INVERT, FROM, TO, SOFT_FROM, SOFT_TO])?;
            let from = integer(fields, FROM, 0, RANGE_VALUE_MAX)?;
            Some(Range {
                invert: flag(fields, INVERT)?,
                kind: RangeKind::Luma {
                    from,
                    to: integer(fields, TO, 0, RANGE_VALUE_MAX)?.max(from),
                    soft_from: integer(fields, SOFT_FROM, 0, RANGE_VALUE_MAX)?,
                    soft_to: integer(fields, SOFT_TO, 0, RANGE_VALUE_MAX)?,
                },
            })
        }
        COLOR => {
            let fields = object(value, &[TYPE, INVERT, TOLERANCE, COLORS])?;
            // Not `list`: the key is required.
            let colors = fields.get(COLORS)?.as_array()?;
            if colors.len() > MAX_RANGE_COLORS {
                return None;
            }
            Some(Range {
                invert: flag(fields, INVERT)?,
                kind: RangeKind::Color {
                    tolerance: integer(fields, TOLERANCE, 0, RANGE_VALUE_MAX)?,
                    colors: colors.iter().map(read_color).collect::<Option<Vec<_>>>()?,
                },
            })
        }
        _ => None,
    }
}

fn read_mask(value: &Value, budget: &mut usize) -> Option<Mask> {
    let fields = object(value, &[ON, INVERT, SHAPE, RANGE, TONE])?;
    let tone = object(fields.get(TONE)?, &TONE_KEYS)?;
    let mut values = [0; 13];
    for (value, key) in values.iter_mut().zip(TONE_KEYS) {
        if let Some(stored) = tone.get(key) {
            *value = number(stored, -EXPOSURE_LIMIT, EXPOSURE_LIMIT)?;
        }
    }
    Some(Mask {
        on: flag(fields, ON)?,
        invert: flag(fields, INVERT)?,
        shape: read_shape(fields.get(SHAPE)?, budget)?,
        range: match fields.get(RANGE) {
            None => None,
            Some(value) => Some(read_range(value)?),
        },
        tone: MaskTone::from_values(values),
    })
}

fn read_spot(value: &Value) -> Option<Spot> {
    let fields = object(value, &[MODE, TARGET, SOURCE, RADIUS, FEATHER, OPACITY])?;
    Some(Spot {
        mode: match fields.get(MODE)?.as_str()? {
            HEAL => SpotMode::Heal,
            CLONE => SpotMode::Clone,
            _ => return None,
        },
        target: point(fields, TARGET)?,
        source: point(fields, SOURCE)?,
        radius: integer(fields, RADIUS, SPOT_RADIUS_MIN, SPOT_RADIUS_MAX)?,
        feather: integer(fields, FEATHER, 0, LOCAL_FEATHER_MAX)?,
        opacity: integer(fields, OPACITY, 1, 100)?,
    })
}

fn read_locals(value: &Value, newest: u32) -> Option<Locals> {
    let fields = object(value, &[V, MASKS, SPOTS, REMOVALS])?;
    let version = fields.get(V)?.as_u64()?;
    if version == 0 || version > u64::from(newest) {
        return None;
    }
    let mut budget = MAX_BRUSH_POINTS;
    let locals = Locals {
        masks: list(fields, MASKS, MAX_MASKS)?
            .iter()
            .map(|mask| read_mask(mask, &mut budget).map(Arc::new))
            .collect::<Option<Vec<_>>>()?,
        spots: list(fields, SPOTS, MAX_SPOTS)?
            .iter()
            .map(read_spot)
            .collect::<Option<Vec<_>>>()?,
        removals: list(fields, REMOVALS, MAX_REMOVALS)?
            .iter()
            .map(|removal| read_removal(removal, &mut budget).map(Arc::new))
            .collect::<Option<Vec<_>>>()?,
    };
    // Content of a later version under an earlier number: an older build would not have known its keys.
    (u64::from(locals.needed_version()) <= version).then_some(locals)
}
