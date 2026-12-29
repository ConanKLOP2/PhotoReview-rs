//! Rust-only, no C# counterpart: the values of a quick edit as develop settings in an XMP sidecar, so that other
//! software starts from a similar look. Pure: bytes in, new bytes out. The app never reads them back as an edit.
//!
//! Settings are only written where there are none, and only replaced or removed while they are still the app's own: a
//! mark in an own namespace holds a digest of every setting. Anything else is another program's and is never touched.
//! The settings go into an `rdf:Description` of their own, so that removing them gives the old bytes back.

use std::collections::HashSet;

use roxmltree::{Document, Node, NodeId};

use crate::edit::recipe::{
    CURVE_UNIT, Calibration, ColorMix, Curves, Detail, EditRecipe, GRAIN_ROUGHNESS_DEFAULT, GRAIN_SIZE_DEFAULT,
    Grading, Grain, PointCurve, Presence, Vignette,
};
use crate::session::store::sha256;

use super::crs_place::{Correction, place};
pub use super::crs_place::{Frame, Placed, RawFrame, needs_frame};
use super::model::{LabelNames, XmpError};
use super::xmp_patch::{
    Splice, apply, before_space, check_changeable, escape, prefix_of, remove, replace, start_tag_end,
};
use super::xmp_read::{self, Found, MAX_XMP_BYTES, METADATA_DATE, NS_RDF, Property};

const NS_SETTINGS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";
/// Every namespace of that family (settings, saved settings, defaults) holds somebody's settings.
const NS_SETTINGS_FAMILY: &str = "http://ns.adobe.com/camera-raw";
const NS_OWN: &str = "urn:photoreview-rs:develop:1.0";
const PREFIX: &str = "crs";
/// Where another program says it turned the photo.
const ORIENTATION: Property = Property {
    ns: "http://ns.adobe.com/tiff/1.0/",
    prefix: "tiff",
    local: "Orientation",
    name: "tiff:Orientation",
};
/// The elements of the linear and of the radial corrections.
const MASKS: [&str; 2] = ["GradientBasedCorrections", "CircularGradientBasedCorrections"];
/// The element of a correction that holds its mask.
const CORRECTION_MASKS: &str = "CorrectionMasks";
const OWN_PREFIX: &str = "prrs";
const MARK: &str = "SettingsDigest";
/// The curve elements: the one of all channels, then red, green and blue.
const CURVES: [&str; 4] = [
    "ToneCurvePV2012",
    "ToneCurvePV2012Red",
    "ToneCurvePV2012Green",
    "ToneCurvePV2012Blue",
];
/// The names of the colour mix bands, in the order of [`ColorMix`].
const BANDS: [&str; 8] = ["Red", "Orange", "Yellow", "Green", "Aqua", "Blue", "Purple", "Magenta"];
/// Hue, saturation and luminance of the grading ranges: shadows, midtones, highlights, the whole picture.
const GRADES: [[&str; 3]; 4] = [
    [
        "SplitToningShadowHue",
        "SplitToningShadowSaturation",
        "ColorGradeShadowLum",
    ],
    ["ColorGradeMidtoneHue", "ColorGradeMidtoneSat", "ColorGradeMidtoneLum"],
    [
        "SplitToningHighlightHue",
        "SplitToningHighlightSaturation",
        "ColorGradeHighlightLum",
    ],
    ["ColorGradeGlobalHue", "ColorGradeGlobalSat", "ColorGradeGlobalLum"],
];
const PROCESS_VERSION: &str = "11.0";
/// How far a curve value of 100 moves its point, in ten-thousandths of the range (`CURVE_REACH` of the renderer).
const CURVE_REACH: i32 = 12;

/// The values of one photo that another program can take over. Each has the range of the recipe.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ToneSettings {
    /// Hundredths of an EV, the exposure of a sensor development included.
    pub exposure: i32,
    pub contrast: i32,
    pub highlights: i32,
    pub shadows: i32,
    pub whites: i32,
    pub blacks: i32,
    pub vibrance: i32,
    pub saturation: i32,
    /// The tone curve at 25, 50 and 75 %.
    pub curve: [i32; 3],
    /// The curve of free points for all channels; it takes the place of `curve`.
    pub points: PointCurve,
    /// The curves of the red, green and blue channel.
    pub channels: [PointCurve; 3],
    pub mix: ColorMix,
    /// Default when it changes no pixel.
    pub grading: Grading,
    pub presence: Presence,
    /// The threshold is never written.
    pub detail: Detail,
    pub vignette: Vignette,
    /// The seed is never written.
    pub grain: Grain,
    pub calibration: Calibration,
    /// The crop and the masks, in the stored picture of the file.
    pub placed: Placed,
}

/// What a recipe holds that is not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeftOut {
    WhiteBalance,
    SensorDevelopment,
    Crop,
    Turns,
    Straighten,
    Perspective,
    Masks,
    /// Some masks are written and others, or a brush, are not.
    SomeMasks,
    Spots,
    SharpenThreshold,
    AiNoise,
    Lens,
}

/// [`placed_settings`] of a photo whose frame is not known: no crop, straightening or mask is written.
pub fn tone_settings(recipe: &EditRecipe) -> (ToneSettings, Vec<LeftOut>) {
    placed_settings(recipe, None)
}

/// The values of `recipe` that can be written, and what of it cannot.
pub fn placed_settings(recipe: &EditRecipe, frame: Option<&Frame>) -> (ToneSettings, Vec<LeftOut>) {
    let recipe = recipe.clamped();
    // Before the parts below are moved out of the recipe.
    let (placed, unplaced) = place(&recipe, frame);
    let written_masks = placed.masks.iter().any(|list| !list.is_empty());
    let develop = recipe.develop;
    let raw = recipe.raw;
    let free = |pick: fn(&Curves) -> &PointCurve| {
        develop
            .curves
            .as_deref()
            .map(|curves| pick(curves).clone())
            .filter(|curve| !curve.is_identity())
            .unwrap_or_default()
    };
    let settings = ToneSettings {
        placed,
        // Both are clamped and the first is 0 without a sensor development, so the sum is at most 500. The camera match
        // (`raw.base_exposure`) is not added: Lightroom brightens a RAW by itself.
        exposure: recipe.exposure.saturating_add(raw.exposure),
        contrast: recipe.contrast,
        highlights: develop.highlights,
        shadows: develop.shadows,
        whites: develop.whites,
        blacks: develop.blacks,
        vibrance: develop.vibrance,
        saturation: develop.saturation,
        curve: develop.curve,
        points: free(|curves| &curves.all),
        channels: [
            free(|curves| &curves.red),
            free(|curves| &curves.green),
            free(|curves| &curves.blue),
        ],
        mix: develop.mix,
        grading: Some(develop.grading)
            .filter(Grading::changes_pixels)
            .unwrap_or_default(),
        presence: develop.presence,
        detail: develop.detail,
        vignette: develop.vignette,
        grain: develop.grain,
        calibration: develop.calibration,
    };
    let locals = recipe.locals.as_deref();
    // `ai_noise` is never written: it names a picture this app made and stores, which no setting of another program can.
    let sensor =
        raw.temperature != 0 || raw.tint != 0 || raw.recovery != 0 || raw.profile != 0 || raw.camera_profile.is_some();
    let left_out = [
        (recipe.temperature != 0 || recipe.tint != 0, LeftOut::WhiteBalance),
        (sensor, LeftOut::SensorDevelopment),
        (unplaced.crop, LeftOut::Crop),
        (recipe.geometry.turns != 0, LeftOut::Turns),
        (unplaced.straighten, LeftOut::Straighten),
        (!recipe.geometry.perspective.is_neutral(), LeftOut::Perspective),
        (unplaced.mask && !written_masks, LeftOut::Masks),
        (unplaced.mask && written_masks, LeftOut::SomeMasks),
        (
            locals.is_some_and(|locals| !locals.spots.is_empty() || locals.removals.iter().any(|removal| removal.on)),
            LeftOut::Spots,
        ),
        (
            develop.detail.sharpen != 0 && develop.detail.threshold != 0,
            LeftOut::SharpenThreshold,
        ),
        (
            recipe.ai_noise.as_deref().is_some_and(|noise| noise.strength > 0),
            LeftOut::AiNoise,
        ),
        (!recipe.lens.is_neutral(), LeftOut::Lens),
    ]
    .into_iter()
    .filter_map(|(held, what)| held.then_some(what))
    .collect();
    (settings, left_out)
}

/// The settings of one document in the app's own form.
#[derive(Clone, Debug)]
pub struct SettingsBlock {
    /// `(name, value)` of the settings namespace, sorted by name.
    values: Vec<(String, String)>,
    /// The points of each of [`CURVES`]; empty without one.
    curves: [Vec<String>; 4],
    /// The corrections of each of [`MASKS`]; empty without one.
    masks: [Vec<Correction>; 2],
    /// The orientation new masks were placed by. Not part of the document, so not compared.
    mask_orientation: Option<i32>,
}

impl PartialEq for SettingsBlock {
    fn eq(&self, other: &Self) -> bool {
        (&self.values, &self.curves, &self.masks) == (&other.values, &other.curves, &other.masks)
    }
}

impl Eq for SettingsBlock {}

impl SettingsBlock {
    /// `None` when there is nothing to write.
    pub fn of(settings: &ToneSettings) -> Option<Self> {
        let mut values: Vec<(String, String)> = Vec::new();
        if settings.exposure != 0 {
            let sign = if settings.exposure < 0 { '-' } else { '+' };
            let size = settings.exposure.unsigned_abs();
            values.push((
                "Exposure2012".to_owned(),
                format!("{sign}{}.{:02}", size / 100, size % 100),
            ));
        }
        let presence = settings.presence;
        let calibration = settings.calibration;
        for (name, value) in [
            ("Contrast2012", settings.contrast),
            ("Highlights2012", settings.highlights),
            ("Shadows2012", settings.shadows),
            ("Whites2012", settings.whites),
            ("Blacks2012", settings.blacks),
            ("Vibrance", settings.vibrance),
            ("Saturation", settings.saturation),
            ("Clarity2012", presence.clarity),
            ("Dehaze", presence.dehaze),
            ("Texture", presence.texture),
            ("RedHue", i32::from(calibration.red_hue)),
            ("RedSaturation", i32::from(calibration.red_saturation)),
            ("GreenHue", i32::from(calibration.green_hue)),
            ("GreenSaturation", i32::from(calibration.green_saturation)),
            ("BlueHue", i32::from(calibration.blue_hue)),
            ("BlueSaturation", i32::from(calibration.blue_saturation)),
            ("ShadowTint", i32::from(calibration.shadow_tint)),
        ] {
            push_signed(&mut values, name, value);
        }
        mix_values(&mut values, &settings.mix);
        grading_values(&mut values, &settings.grading);
        effect_values(&mut values, settings);
        values.extend(settings.placed.crop.iter().cloned());
        let masks = settings.placed.masks.clone();

        let mut curves: [Vec<String>; 4] = Default::default();
        if !settings.points.is_empty() {
            curves[0] = free_points(&settings.points);
        } else if settings.curve != [0; 3] {
            curves[0] = curve_points(settings.curve);
        }
        for (points, channel) in curves.iter_mut().skip(1).zip(&settings.channels) {
            if !channel.is_empty() {
                *points = free_points(channel);
            }
        }
        if curves.iter().any(|points| !points.is_empty()) {
            values.push(("ToneCurveName2012".to_owned(), "Custom".to_owned()));
        }
        if values.is_empty() && masks.iter().all(Vec::is_empty) {
            return None;
        }
        values.push(("HasSettings".to_owned(), "True".to_owned()));
        values.push(("ProcessVersion".to_owned(), PROCESS_VERSION.to_owned()));
        values.sort();
        Some(Self {
            values,
            curves,
            masks,
            mask_orientation: settings.placed.orientation,
        })
    }

    /// What the mark holds.
    pub fn digest(&self) -> String {
        // U+0001 cannot occur in XML text, so no two blocks give the same bytes.
        let mut text = String::new();
        for (name, value) in &self.values {
            text.push_str(&format!("{name}\u{1}{value}\u{1}"));
        }
        text.push('\u{1}');
        let [all, channels @ ..] = &self.curves;
        for point in all {
            text.push_str(&format!("{point}\u{1}"));
        }
        // A channel curve is led by its name, which no point can be, so that the same points of two channels differ.
        // Without one the bytes are those of earlier versions.
        for (name, points) in CURVES.iter().skip(1).zip(channels) {
            if !points.is_empty() {
                text.push_str(&format!("{name}\u{1}"));
                for point in points {
                    text.push_str(&format!("{point}\u{1}"));
                }
            }
        }
        // Led by the name of their element, which nothing above can be; without masks the bytes are those of earlier
        // versions.
        for (name, corrections) in MASKS.iter().zip(&self.masks) {
            if corrections.is_empty() {
                continue;
            }
            text.push_str(&format!("{name}\u{1}"));
            for correction in corrections {
                for pairs in [&correction.values, &correction.mask] {
                    for (name, value) in pairs {
                        text.push_str(&format!("{name}\u{1}{value}\u{1}"));
                    }
                    text.push('\u{1}');
                }
            }
        }
        sha256(text.as_bytes())
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// `+n` or `-n`; nothing for 0.
fn push_signed(values: &mut Vec<(String, String)>, name: &str, value: i32) {
    if value != 0 {
        values.push((name.to_owned(), format!("{value:+}")));
    }
}

/// A value without sign; nothing for 0.
fn push_unsigned(values: &mut Vec<(String, String)>, name: &str, value: i32) {
    if value != 0 {
        values.push((name.to_owned(), value.to_string()));
    }
}

fn mix_values(values: &mut Vec<(String, String)>, mix: &ColorMix) {
    for (kind, levels) in [
        ("Hue", mix.hue),
        ("Saturation", mix.saturation),
        ("Luminance", mix.luminance),
    ] {
        for (band, level) in BANDS.iter().zip(levels) {
            push_signed(values, &format!("{kind}Adjustment{band}"), i32::from(level));
        }
    }
}

/// Nothing for a grading that changes no pixel.
fn grading_values(values: &mut Vec<(String, String)>, grading: &Grading) {
    if !grading.changes_pixels() {
        return;
    }
    for (range, [hue, saturation, luminance]) in GRADES.into_iter().enumerate() {
        let held = |levels: &[i8; 4]| levels.get(range).copied().map_or(0, i32::from);
        let degrees = grading.hue.get(range).copied().map_or(0, i32::from);
        push_unsigned(values, hue, degrees);
        push_unsigned(values, saturation, held(&grading.saturation));
        push_signed(values, luminance, held(&grading.luminance));
    }
    // Stored around the default of 50; written even at it, as a reader may take another value without one.
    let blending = i32::from(grading.blending).saturating_add(50);
    values.push(("ColorGradeBlending".to_owned(), blending.to_string()));
    push_signed(values, "SplitToningBalance", i32::from(grading.balance));
}

/// Sharpening, noise reduction, vignette and grain. The values that shape one are written only with its amount.
fn effect_values(values: &mut Vec<(String, String)>, settings: &ToneSettings) {
    let detail = settings.detail;
    if detail.sharpen > 0 {
        push_unsigned(values, "Sharpness", detail.sharpen);
        // Tenths of a pixel, 5 to 30.
        let tenths = detail.radius.saturating_add(10);
        values.push(("SharpenRadius".to_owned(), format!("+{}.{}", tenths / 10, tenths % 10)));
    }
    push_unsigned(values, "LuminanceSmoothing", detail.noise_luminance);
    push_unsigned(values, "ColorNoiseReduction", detail.noise_color);
    let vignette = settings.vignette;
    if vignette.amount != 0 {
        push_signed(values, "PostCropVignetteAmount", vignette.amount);
        // Stored -100..=100 around the middle, written 0..=100.
        let share = |value: i32| value.saturating_add(101) / 2;
        for (name, value) in [
            ("PostCropVignetteMidpoint", vignette.midpoint),
            ("PostCropVignetteFeather", vignette.feather),
        ] {
            values.push((name.to_owned(), share(value).to_string()));
        }
    }
    let grain = settings.grain;
    if grain.amount != 0 {
        push_unsigned(values, "GrainAmount", i32::from(grain.amount));
        for (name, value, default) in [
            ("GrainSize", grain.size, GRAIN_SIZE_DEFAULT),
            ("GrainFrequency", grain.roughness, GRAIN_ROUGHNESS_DEFAULT),
        ] {
            values.push((name.to_owned(), i32::from(value).saturating_add(default).to_string()));
        }
    }
}

/// The points of `curve` on the scale 0 to 255. An input that rounds to the one before is dropped.
fn free_points(curve: &PointCurve) -> Vec<String> {
    let level = |parts: u16| (255 * u32::from(parts) + 5_000) / u32::from(CURVE_UNIT);
    let mut points: Vec<(u32, u32)> = curve
        .0
        .iter()
        .map(|&(input, output)| (level(input), level(output)))
        .collect();
    points.dedup_by_key(|point| point.0);
    points
        .into_iter()
        .map(|(input, output)| format!("{input}, {output}"))
        .collect()
}

/// The end points and the points at 25, 50 and 75 % of the input, on the scale 0 to 255.
fn curve_points(curve: [i32; 3]) -> Vec<String> {
    // Ten-thousandths of the range to 0..=255, rounded. Never negative: a value moves a point by less than a quarter.
    let level = |parts: i32| (255 * parts + 5_000) / 10_000;
    let mut points = vec!["0, 0".to_owned()];
    for (quarter, value) in [2_500, 5_000, 7_500].into_iter().zip(curve) {
        let moved = quarter + CURVE_REACH * value.clamp(-100, 100);
        points.push(format!("{}, {}", level(quarter), level(moved)));
    }
    points.push("255, 255".to_owned());
    points
}

/// Whose settings a document holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsState {
    /// None: they may be written.
    Absent,
    /// The app's own, unchanged: they may be replaced or removed.
    Ours(SettingsBlock),
    /// Another program's, or the app's own after a change: not a byte may change.
    Foreign,
}

/// Whose settings the document in `bytes` holds.
pub fn settings_state(bytes: &[u8]) -> Result<SettingsState, XmpError> {
    let document = xmp_read::parse(bytes)?;
    let descriptions = xmp_read::descriptions(&document)?;
    Ok(state_of(&document, &descriptions))
}

fn is_setting(namespace: Option<&str>) -> bool {
    namespace.is_some_and(|namespace| namespace.starts_with(NS_SETTINGS_FAMILY))
}

/// The points of a curve element in the one shape the app writes.
fn curve_of(element: Node<'_, '_>) -> Option<Vec<String>> {
    let blank = |node: &Node<'_, '_>| node.is_text() && node.text().is_none_or(|text| text.trim().is_empty());
    if element.attributes().len() != 0 {
        return None;
    }
    let mut children = element.children().filter(|child| !blank(child));
    let array = children.next()?;
    if children.next().is_some() || !array.has_tag_name((NS_RDF, "Seq")) || array.attributes().len() != 0 {
        return None;
    }
    array
        .children()
        .filter(|child| !blank(child))
        .map(|item| {
            let plain = item.has_tag_name((NS_RDF, "li"))
                && item.attributes().len() == 0
                && item.children().all(|child| child.is_text());
            plain.then(|| item.children().filter_map(|child| child.text()).collect())
        })
        .collect()
}

fn is_blank(node: &Node<'_, '_>) -> bool {
    node.is_text() && node.text().is_none_or(|text| text.trim().is_empty())
}

/// The one child of `node` beside white space, when it is the element `name`.
fn only<'a, 'input>(node: Node<'a, 'input>, name: (&str, &str)) -> Option<Node<'a, 'input>> {
    let mut children = node.children().filter(|child| !is_blank(child));
    let child = children.next()?;
    (children.next().is_none() && child.has_tag_name(name)).then_some(child)
}

/// The attributes of `node`, all of the settings namespace, sorted by name.
fn setting_attributes(node: Node<'_, '_>) -> Option<Vec<(String, String)>> {
    let mut values = node
        .attributes()
        .map(|attribute| {
            (attribute.namespace() == Some(NS_SETTINGS))
                .then(|| (attribute.name().to_owned(), attribute.value().to_owned()))
        })
        .collect::<Option<Vec<_>>>()?;
    values.sort();
    Some(values)
}

/// The corrections of a mask element in the one shape the app writes.
fn corrections_of(element: Node<'_, '_>) -> Option<Vec<Correction>> {
    let bare = |node: Node<'_, '_>| node.attributes().len() == 0;
    let list = only(element, (NS_RDF, "Seq"))?;
    if !bare(element) || !bare(list) {
        return None;
    }
    let found = list
        .children()
        .filter(|child| !is_blank(child))
        .map(|item| {
            if !item.has_tag_name((NS_RDF, "li")) || !bare(item) {
                return None;
            }
            let description = only(item, (NS_RDF, "Description"))?;
            let holder = only(description, (NS_SETTINGS, CORRECTION_MASKS))?;
            let inner = only(holder, (NS_RDF, "Seq"))?;
            let mask = only(inner, (NS_RDF, "li"))?;
            if !bare(holder) || !bare(inner) || !mask.children().all(|child| is_blank(&child)) {
                return None;
            }
            Some(Correction {
                values: setting_attributes(description)?,
                mask: setting_attributes(mask)?,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!found.is_empty()).then_some(found)
}

fn state_of<'a, 'input>(document: &'a Document<'input>, descriptions: &[Node<'a, 'input>]) -> SettingsState {
    let mut values: Vec<(String, String)> = Vec::new();
    let mut curves: [Option<Vec<String>>; 4] = Default::default();
    let mut masks: [Option<Vec<Correction>>; 2] = Default::default();
    let mut marks: Vec<&str> = Vec::new();
    // Sets and a stack of its own, not `ancestors` and `contains`: those are quadratic on a large or deep document.
    let tops: HashSet<NodeId> = descriptions.iter().map(Node::id).collect();
    // In document order. A mask element read as a whole does not put its children here.
    let mut open = vec![document.root()];
    while let Some(node) = open.pop() {
        if !node.is_element() {
            open.extend(node.children().rev());
            continue;
        }
        let top = tops.contains(&node.id());
        for attribute in node.attributes() {
            if is_setting(attribute.namespace()) {
                if !top || attribute.namespace() != Some(NS_SETTINGS) {
                    return SettingsState::Foreign;
                }
                values.push((attribute.name().to_owned(), attribute.value().to_owned()));
            } else if top && attribute.namespace() == Some(NS_OWN) && attribute.name() == MARK {
                marks.push(attribute.value());
            }
        }
        if is_setting(node.tag_name().namespace()) {
            let parented = node.parent().is_some_and(|parent| tops.contains(&parent.id()));
            let kind = MASKS
                .iter()
                .position(|name| parented && node.has_tag_name((NS_SETTINGS, *name)));
            if let Some(kind) = kind
                && let Some(slot) = masks.get_mut(kind)
            {
                match corrections_of(node) {
                    Some(found) if slot.is_none() => *slot = Some(found),
                    _ => return SettingsState::Foreign,
                }
                continue;
            }
            // A second element of one name finds its slot taken.
            let slot = curves
                .iter_mut()
                .zip(CURVES)
                .find(|(_, name)| parented && node.has_tag_name((NS_SETTINGS, *name)))
                .map(|(slot, _)| slot)
                .filter(|slot| slot.is_none());
            match (slot, curve_of(node)) {
                (Some(slot), Some(points)) => *slot = Some(points),
                _ => return SettingsState::Foreign,
            }
        }
        open.extend(node.children().rev());
    }
    if values.is_empty() && curves.iter().all(Option::is_none) && masks.iter().all(Option::is_none) {
        return SettingsState::Absent;
    }
    values.sort();
    let block = SettingsBlock {
        values,
        curves: curves.map(Option::unwrap_or_default),
        masks: masks.map(Option::unwrap_or_default),
        mask_orientation: None,
    };
    match marks.as_slice() {
        [mark] if *mark == block.digest() => SettingsState::Ours(block),
        _ => SettingsState::Foreign,
    }
}

/// Give the document in `bytes` the settings `block`, `None` removing the app's own.
///
/// Returns `None` when the document already says so, [`XmpError::ForeignSettings`] when the settings in it are not the
/// app's. Otherwise only the settings and an already present `xmp:MetadataDate` differ from the input.
pub fn patch_settings(
    bytes: &[u8],
    block: Option<&SettingsBlock>,
    metadata_date: &str,
) -> Result<Option<Vec<u8>>, XmpError> {
    let names = LabelNames::default();
    let document = xmp_read::parse(bytes)?;
    let rdf = xmp_read::rdf(&document)?;
    let descriptions = xmp_read::descriptions(&document)?;
    let held = match state_of(&document, &descriptions) {
        SettingsState::Foreign => return Err(XmpError::ForeignSettings),
        SettingsState::Absent => None,
        SettingsState::Ours(held) => Some(held),
    };
    if held.as_ref() == block {
        return Ok(None);
    }
    check_changeable(&descriptions, &names, metadata_date)?;
    // Masks are placed by the orientation of the file; a photo turned by another program is left as it is.
    if let Some(orientation) = block.and_then(|block| block.mask_orientation) {
        let own = orientation.to_string();
        let turned = xmp_read::find(&descriptions, ORIENTATION)
            .iter()
            .any(|found| found.value().as_deref() != Some(own.as_str()));
        if turned {
            return Err(XmpError::TurnedElsewhere);
        }
    }

    let text = document.input_text();
    let mut splices: Vec<Splice> = Vec::new();
    for &description in &descriptions {
        splices.extend(removals(text, description));
    }
    if let Some(block) = block {
        splices.push(insertion(text, rdf, &descriptions, block));
    }
    for found in xmp_read::find(&descriptions, METADATA_DATE) {
        if found.value().as_deref() != Some(metadata_date) {
            splices.push(replace(text, &found, metadata_date));
        }
    }

    let patched = apply(text, splices);
    if patched.len() > MAX_XMP_BYTES {
        return Err(XmpError::TooLarge);
    }
    // Never hand out a document this module would refuse to read, or would not take for its own.
    xmp_read::read(patched.as_bytes(), &names)?;
    let expected = block.map_or(SettingsState::Absent, |block| SettingsState::Ours(block.clone()));
    if settings_state(patched.as_bytes())? != expected {
        return Err(XmpError::InvalidText);
    }
    Ok(Some(patched.into_bytes()))
}

/// What takes the app's settings and mark out of `description`: the whole element when it holds nothing else.
fn removals(text: &str, description: Node<'_, '_>) -> Vec<Splice> {
    let own = |namespace: Option<&str>| namespace == Some(NS_SETTINGS) || namespace == Some(NS_OWN);
    let attributes: Vec<_> = description.attributes().filter(|a| own(a.namespace())).collect();
    let children: Vec<_> = description
        .children()
        .filter(|child| child.is_element() && own(child.tag_name().namespace()))
        .collect();
    if attributes.is_empty() && children.is_empty() {
        return Vec::new();
    }
    let nothing_else = description
        .attributes()
        .all(|a| own(a.namespace()) || (a.namespace() == Some(NS_RDF) && a.name() == "about"))
        && description.children().all(|child| {
            if child.is_element() {
                own(child.tag_name().namespace())
            } else {
                child.is_text() && child.text().is_none_or(|text| text.trim().is_empty())
            }
        });
    if nothing_else {
        let range = description.range();
        return vec![(before_space(text, range.start)..range.end, String::new())];
    }
    attributes
        .into_iter()
        .map(|attribute| remove(text, &Found::Attribute(description, attribute)))
        .chain(
            children
                .into_iter()
                .map(|child| remove(text, &Found::Element(description, child))),
        )
        .collect()
}

/// The element `name` with `corrections`; nothing without one.
fn push_corrections(added: &mut String, (line, rdf): (&str, &str), name: &str, corrections: &[Correction]) {
    if corrections.is_empty() {
        return;
    }
    let attributes = |pairs: &[(String, String)], indent: &str| -> String {
        let mut text = String::new();
        for (name, value) in pairs {
            text.push_str(&format!("{line}{indent}{PREFIX}:{name}=\"{}\"", escape(value)));
        }
        text
    };
    added.push_str(&format!("{line}   <{PREFIX}:{name}>{line}    <{rdf}:Seq>"));
    for correction in corrections {
        let values = attributes(&correction.values, "        ");
        let mask = attributes(&correction.mask, "           ");
        added.push_str(&format!("{line}     <{rdf}:li>{line}      <{rdf}:Description{values}>"));
        added.push_str(&format!(
            "{line}       <{PREFIX}:{CORRECTION_MASKS}>{line}        <{rdf}:Seq>"
        ));
        added.push_str(&format!("{line}         <{rdf}:li{mask}/>"));
        added.push_str(&format!(
            "{line}        </{rdf}:Seq>{line}       </{PREFIX}:{CORRECTION_MASKS}>"
        ));
        added.push_str(&format!("{line}      </{rdf}:Description>{line}     </{rdf}:li>"));
    }
    added.push_str(&format!("{line}    </{rdf}:Seq>{line}   </{PREFIX}:{name}>"));
}

/// A Description with `block` as the last child of `rdf:RDF`.
fn insertion(text: &str, rdf: Node<'_, '_>, descriptions: &[Node<'_, '_>], block: &SettingsBlock) -> Splice {
    let line = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let declared = prefix_of(rdf, NS_RDF);
    let prefix = declared.unwrap_or("rdf");
    let about = descriptions
        .iter()
        .find_map(|description| description.attribute((NS_RDF, "about")))
        .unwrap_or_default();

    let mut added = format!("{line}  <{prefix}:Description {prefix}:about=\"{}\"", escape(about));
    let mut attribute = |name: String, value: &str| {
        added.push_str(&format!("{line}    {name}=\"{}\"", escape(value)));
    };
    if declared.is_none() {
        attribute(format!("xmlns:{prefix}"), NS_RDF);
    }
    attribute(format!("xmlns:{PREFIX}"), NS_SETTINGS);
    attribute(format!("xmlns:{OWN_PREFIX}"), NS_OWN);
    attribute(format!("{OWN_PREFIX}:{MARK}"), &block.digest());
    for (name, value) in &block.values {
        attribute(format!("{PREFIX}:{name}"), value);
    }
    if block.curves.iter().all(Vec::is_empty) && block.masks.iter().all(Vec::is_empty) {
        added.push_str("/>");
    } else {
        added.push('>');
        for (name, points) in CURVES.iter().zip(&block.curves) {
            if points.is_empty() {
                continue;
            }
            added.push_str(&format!("{line}   <{PREFIX}:{name}>{line}    <{prefix}:Seq>"));
            for point in points {
                added.push_str(&format!("{line}     <{prefix}:li>{}</{prefix}:li>", escape(point)));
            }
            added.push_str(&format!("{line}    </{prefix}:Seq>{line}   </{PREFIX}:{name}>"));
        }
        for (name, corrections) in MASKS.iter().zip(&block.masks) {
            push_corrections(&mut added, (line, prefix), name, corrections);
        }
        added.push_str(&format!("{line}  </{prefix}:Description>"));
    }

    let range = rdf.range();
    let open_end = start_tag_end(text, range.start);
    if text[..open_end].ends_with('/') {
        let name = text[range.start + 1..open_end]
            .split([' ', '\t', '\r', '\n', '/'])
            .next()
            .unwrap_or_default();
        (open_end - 1..open_end + 1, format!(">{added}{line}</{name}>"))
    } else {
        let close = text[..range.end].rfind("</").unwrap_or(range.end);
        let at = before_space(text, close);
        (at..at, added)
    }
}
