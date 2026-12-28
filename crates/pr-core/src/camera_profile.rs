//! Rust-only (no C# counterpart): camera profiles (DCP, DNG specification) as data. No file access here: the reader
//! and the maths are in `pr_imaging::develop::camera_profile`.

use std::fmt;

/// A 3 x 3 matrix, row by row.
pub type Matrix3 = [[f64; 3]; 3];

/// A hue / saturation / value table of a profile.
#[derive(Debug, Clone, PartialEq)]
pub struct HueSatMap {
    pub hue_divisions: usize,
    pub saturation_divisions: usize,
    pub value_divisions: usize,
    /// The value axis is looked up and scaled in its sRGB encoding, not linearly.
    pub srgb_value: bool,
    /// Hue shift in degrees, saturation factor, value factor; value is the outer loop, hue the middle one, saturation
    /// the inner one.
    pub entries: Vec<[f32; 3]>,
}

/// What one `.dcp` file says. Matrices and tables with the number 2 belong to the second calibration illuminant.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraProfile {
    /// Empty when the file names no camera.
    pub unique_camera_model: String,
    pub name: String,
    pub copyright: String,
    pub embed_policy: u32,
    /// EXIF light source codes; 0 is unknown.
    pub illuminant1: u16,
    pub illuminant2: u16,
    /// XYZ to camera.
    pub color_matrix1: Matrix3,
    pub color_matrix2: Option<Matrix3>,
    /// White balanced camera to XYZ D50.
    pub forward_matrix1: Option<Matrix3>,
    pub forward_matrix2: Option<Matrix3>,
    pub hue_sat_map1: Option<HueSatMap>,
    pub hue_sat_map2: Option<HueSatMap>,
    pub look_table: Option<HueSatMap>,
    /// `[input, output]` points from input 0 to input 1; empty when the profile has no curve.
    pub tone_curve: Vec<[f32; 2]>,
    /// In stops.
    pub baseline_exposure_offset: f64,
}

/// A profile made for another camera than the one of the photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CameraMismatch {
    pub profile_camera: String,
    pub photo_camera: String,
}

impl fmt::Display for CameraMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the profile is for \"{}\", the photo is from \"{}\"",
            self.profile_camera, self.photo_camera
        )
    }
}

impl std::error::Error for CameraMismatch {}

/// Lower case words.
fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_lowercase).collect()
}

/// `Ok` when the camera the profile names is the camera of the photo (EXIF `make` and `model`), ignoring case: the
/// model alone, or after the make or its first word (not repeating a brand the model already starts with).
pub fn matches_camera(profile: &CameraProfile, make: &str, model: &str) -> Result<(), CameraMismatch> {
    let wanted = words(&profile.unique_camera_model);
    let make_words = words(make);
    let model_words = words(model);
    let brand = make_words.first();
    let short = match (brand, model_words.split_first()) {
        (Some(brand), Some((first, rest))) if first == brand => rest,
        _ => model_words.as_slice(),
    };
    let after = |prefix: &[String]| !short.is_empty() && wanted.strip_prefix(prefix) == Some(short);
    let matches = !wanted.is_empty()
        && !model_words.is_empty()
        && (wanted == model_words
            || (!make_words.is_empty() && after(&make_words))
            || brand.is_some_and(|brand| after(std::slice::from_ref(brand))));
    if matches {
        return Ok(());
    }
    let photo = format!("{} {}", make.trim(), model.trim());
    Err(CameraMismatch {
        profile_camera: profile.unique_camera_model.clone(),
        photo_camera: photo.trim().to_owned(),
    })
}
