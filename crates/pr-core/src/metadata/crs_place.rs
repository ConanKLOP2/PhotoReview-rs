//! Rust-only: the crop, the straightening and the masks of an edit as places in the stored picture of a RAW, the frame
//! the develop settings of a sidecar use. Pure geometry: the caller reads the file.

use crate::edit::local::{LOCALS_SCALE, Locals, Mask, MaskTone, Point, Shape};
use crate::edit::recipe::EditRecipe;

/// What the RAW file says about its picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawFrame {
    /// The EXIF orientation of the file.
    pub orientation: i32,
    /// The size of the whole developed picture, orientation applied.
    pub width: i32,
    pub height: i32,
}

/// Where the edit of one photo lies.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub raw: RawFrame,
    /// The upright size of the picture the edit was made on.
    pub picture: (i32, i32),
    /// The size of `picture` once straightened by the recipe.
    pub straightened: (i32, i32),
}

impl Frame {
    /// Places of the picture can be told as places of the stored one: the orientation is not mirrored, it fits the
    /// shape of the developed picture, and the edit was made on a picture of that shape (within 0.5 %).
    fn usable(&self) -> bool {
        let RawFrame {
            orientation,
            width,
            height,
        } = self.raw;
        let turned = matches!(orientation, 6 | 8);
        let (across, down) = self.picture;
        if !matches!(orientation, 1 | 3 | 6 | 8) || width <= 0 || height <= 0 || across <= 0 || down <= 0 {
            return false;
        }
        // A sensor is wider than high, so a file turned on its side shows a picture higher than wide.
        if width != height && turned != (height > width) {
            return false;
        }
        let shape = f64::from(across) * f64::from(height) / (f64::from(down) * f64::from(width));
        (shape - 1.0).abs() <= 0.005
    }

    /// The place `(u, v)` of the upright picture, in parts of its width and height, in the stored one.
    fn stored(&self, u: f64, v: f64) -> (f64, f64) {
        match self.raw.orientation {
            3 => (1.0 - u, 1.0 - v),
            6 => (v, 1.0 - u),
            8 => (1.0 - v, u),
            _ => (u, v),
        }
    }
}

/// One correction with its one mask: `(name, value)` of the settings namespace, each sorted by name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Correction {
    pub values: Vec<(String, String)>,
    pub mask: Vec<(String, String)>,
}

/// The parts of the settings that have a place in the picture.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Placed {
    /// The crop values; empty for the whole picture.
    pub(super) crop: Vec<(String, String)>,
    /// The linear and the radial corrections.
    pub(super) masks: [Vec<Correction>; 2],
    /// The orientation the masks were placed by; `None` without masks.
    pub(super) orientation: Option<i32>,
}

/// What of the crop, the straightening and the masks could not be placed.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Unplaced {
    pub crop: bool,
    pub straighten: bool,
    /// A mask that does something was not written.
    pub mask: bool,
}

/// Whether the settings of `recipe` need the [`Frame`] of the photo.
pub fn needs_frame(recipe: &EditRecipe) -> bool {
    let recipe = recipe.clamped();
    recipe.crop.is_some()
        || recipe.geometry.straighten != 0
        || recipe
            .locals
            .as_deref()
            .is_some_and(|locals| locals.masks.iter().any(|mask| acts(mask)))
}

/// The mask is on and changes something.
fn acts(mask: &Mask) -> bool {
    mask.on && mask.tone != MaskTone::default()
}

/// `recipe` is clamped.
pub(super) fn place(recipe: &EditRecipe, frame: Option<&Frame>) -> (Placed, Unplaced) {
    let frame = frame.filter(|frame| frame.usable());
    let mut placed = Placed::default();
    let mut unplaced = Unplaced::default();

    let geometry = recipe.geometry;
    // Each of these moves pixels in a way the crop of another program does not know.
    let bent = !geometry.perspective.is_neutral()
        || recipe.lens.warps()
        || recipe.lens.database != 0
        || (recipe.raw.is_on() && recipe.raw.profile != 0);
    match frame.filter(|_| !bent) {
        Some(frame) => placed.crop = crop_values(recipe, frame),
        None => {
            unplaced.crop = recipe.crop.is_some();
            unplaced.straighten = geometry.straighten != 0;
        }
    }

    let locals: Option<&Locals> = recipe.locals.as_deref();
    for mask in locals.iter().flat_map(|locals| &locals.masks).filter(|mask| acts(mask)) {
        // Full and empty at one point, the app selects nothing: there is nothing to write.
        if !mask.invert && mask.range.is_none() && matches!(mask.shape, Shape::Linear { from, to } if from == to) {
            continue;
        }
        let written = frame.and_then(|frame| correction(mask, frame).map(|made| (frame, made)));
        match written {
            Some((frame, (kind, made))) => {
                if let Some(list) = placed.masks.get_mut(kind) {
                    list.push(made);
                    placed.orientation = Some(frame.raw.orientation);
                }
            }
            None => unplaced.mask = true,
        }
    }
    (placed, unplaced)
}

/// Six decimals, as other programs write places.
fn real(value: f64) -> String {
    // Adding 0 turns -0 into 0.
    format!("{:.6}", value + 0.0)
}

fn pair(name: &str, value: impl Into<String>) -> (String, String) {
    (name.to_owned(), value.into())
}

/// The crop frame: the upper left and lower right corner of the tilted frame in the stored picture, and its angle.
fn crop_values(recipe: &EditRecipe, frame: &Frame) -> Vec<(String, String)> {
    let straighten = recipe.geometry.straighten;
    let (across, deep) = frame.straightened;
    let rect = recipe.crop.unwrap_or_default().rect(across, deep);
    if straighten == 0 && rect.is_full(across, deep) {
        return Vec::new();
    }
    let (width, height) = (f64::from(frame.picture.0), f64::from(frame.picture.1));
    let (sin, cos) = (f64::from(straighten) / 100.0).to_radians().sin_cos();
    // The corner at `(x, y)` of the straightened picture, turned back by the angle about the middle.
    let corner = |x: i32, y: i32| {
        let a = f64::from(x) - f64::from(across) / 2.0;
        let b = f64::from(y) - f64::from(deep) / 2.0;
        let u = (width / 2.0 + a * cos + b * sin) / width;
        let v = (height / 2.0 + b * cos - a * sin) / height;
        frame.stored(u, v)
    };
    let (left, top) = (rect.x, rect.y);
    let (right, bottom) = (rect.x.saturating_add(rect.width), rect.y.saturating_add(rect.height));
    // The corners that are the upper left and the lower right one in the stored picture.
    let (first, last) = match frame.raw.orientation {
        3 => ((right, bottom), (left, top)),
        6 => ((right, top), (left, bottom)),
        8 => ((left, bottom), (right, top)),
        _ => ((left, top), (right, bottom)),
    };
    let (first, last) = (corner(first.0, first.1), corner(last.0, last.1));
    let edge = |value: f64| real(value.clamp(0.0, 1.0));
    let angle = if straighten == 0 {
        "0".to_owned()
    } else {
        format!("{:.2}", -f64::from(straighten) / 100.0)
    };
    vec![
        pair("CropAngle", angle),
        pair("CropBottom", edge(last.1)),
        pair("CropConstrainToWarp", "0"),
        pair("CropLeft", edge(first.0)),
        pair("CropRight", edge(last.0)),
        pair("CropTop", edge(first.1)),
        pair("HasCrop", "True"),
    ]
}

/// The list (0 linear, 1 radial) and the correction of `mask`; `None` for a mask that has no counterpart.
fn correction(mask: &Mask, frame: &Frame) -> Option<(usize, Correction)> {
    if mask.range.is_some() {
        return None;
    }
    let part = |value: i32| f64::from(value) / f64::from(LOCALS_SCALE);
    let place = |point: Point| frame.stored(part(point.x), part(point.y));
    let (kind, mut shape) = match mask.shape {
        // Inverted, such a mask selects everything, which no gradient says.
        Shape::Linear { from, to } if from != to => {
            // `1 - S(t)` is `S(1 - t)`: an inverted gradient is the same one with its ends changed.
            let (full, zero) = if mask.invert { (to, from) } else { (from, to) };
            let (full, zero) = (place(full), place(zero));
            let shape = vec![
                pair("What", "Mask/Gradient"),
                pair("FullX", real(full.0)),
                pair("FullY", real(full.1)),
                pair("ZeroX", real(zero.0)),
                pair("ZeroY", real(zero.1)),
            ];
            (0, shape)
        }
        // Only an ellipse along the axes: what the box of a tilted one means is not known.
        Shape::Radial {
            center,
            rx,
            ry,
            angle,
            feather,
        } if angle % 9_000 == 0 => {
            let (rx, ry) = if angle.unsigned_abs() == 9_000 {
                (ry, rx)
            } else {
                (rx, ry)
            };
            // Radii are parts of the long side; the box is in parts of each side.
            let (width, height) = (f64::from(frame.picture.0), f64::from(frame.picture.1));
            let long = width.max(height);
            let (mut half_x, mut half_y) = (part(rx) * long / width, part(ry) * long / height);
            if matches!(frame.raw.orientation, 6 | 8) {
                (half_x, half_y) = (half_y, half_x);
            }
            let (x, y) = place(center);
            let shape = vec![
                pair("What", "Mask/CircularGradient"),
                pair("Top", real(y - half_y)),
                pair("Left", real(x - half_x)),
                pair("Bottom", real(y + half_y)),
                pair("Right", real(x + half_x)),
                pair("Angle", "0"),
                pair("Midpoint", "50"),
                pair("Roundness", "0"),
                pair("Feather", feather.to_string()),
                pair("Flipped", if mask.invert { "false" } else { "true" }),
                pair("Version", "2"),
            ];
            (1, shape)
        }
        _ => return None,
    };
    shape.push(pair("MaskValue", "1.000000"));
    shape.sort();

    let tone = mask.tone;
    let mut values = vec![
        pair("What", "Correction"),
        pair("CorrectionAmount", "1.000000"),
        pair("CorrectionActive", "true"),
    ];
    // Exposure is told in quarters of its range of 4 EV, the sliders in parts of 100.
    for (name, value, full) in [
        ("LocalExposure2012", tone.exposure, 400.0),
        ("LocalContrast2012", tone.contrast, 100.0),
        ("LocalHighlights2012", tone.highlights, 100.0),
        ("LocalShadows2012", tone.shadows, 100.0),
        ("LocalWhites2012", tone.whites, 100.0),
        ("LocalBlacks2012", tone.blacks, 100.0),
        ("LocalClarity2012", tone.clarity, 100.0),
        ("LocalTexture", tone.texture, 100.0),
        ("LocalSaturation", tone.saturation, 100.0),
        ("LocalSharpness", tone.sharpness, 100.0),
        ("LocalLuminanceNoise", tone.noise, 100.0),
        ("LocalTemperature", tone.temperature, 100.0),
        ("LocalTint", tone.tint, 100.0),
    ] {
        if value != 0 {
            values.push(pair(name, real(f64::from(value) / full)));
        }
    }
    values.sort();
    Some((kind, Correction { values, mask: shape }))
}
