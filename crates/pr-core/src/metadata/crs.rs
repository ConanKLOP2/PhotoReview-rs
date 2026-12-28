//! Rust-only, no C# counterpart: the tone values of a quick edit as develop settings in an XMP sidecar, so that other
//! software starts from a similar look. Pure: bytes in, new bytes out. The app never reads them back as an edit.
//!
//! Settings are only written where there are none, and only replaced or removed while they are still the app's own: a
//! mark in an own namespace holds a digest of every setting. Anything else is another program's and is never touched.
//! The settings go into an `rdf:Description` of their own, so that removing them gives the old bytes back.

use roxmltree::{Document, Node};

use crate::edit::recipe::{CURVE_UNIT, Calibration, EditRecipe, PointCurve};
use crate::session::store::sha256;

use super::model::{LabelNames, XmpError};
use super::xmp_patch::{
    Splice, apply, before_space, check_changeable, escape, prefix_of, remove, replace, start_tag_end,
};
use super::xmp_read::{self, Found, MAX_XMP_BYTES, METADATA_DATE, NS_RDF};

const NS_SETTINGS: &str = "http://ns.adobe.com/camera-raw-settings/1.0/";
/// Every namespace of that family (settings, saved settings, defaults) holds somebody's settings.
const NS_SETTINGS_FAMILY: &str = "http://ns.adobe.com/camera-raw";
const NS_OWN: &str = "urn:photoreview-rs:develop:1.0";
const PREFIX: &str = "crs";
const OWN_PREFIX: &str = "prrs";
const MARK: &str = "SettingsDigest";
const CURVE: &str = "ToneCurvePV2012";
const PROCESS_VERSION: &str = "11.0";
/// How far a curve value of 100 moves its point, in ten-thousandths of the range (`CURVE_REACH` of the renderer).
const CURVE_REACH: i32 = 12;

/// The values of one photo that another program can take over. Each has the range of the recipe.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ToneSettings {
    /// Hundredths of an EV.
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
    pub calibration: Calibration,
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
    Spots,
    ChannelCurves,
    ColourMix,
    ColourGrading,
    Clarity,
    Dehaze,
    Texture,
    Sharpening,
    NoiseReduction,
    Vignette,
    Grain,
    Lens,
}

/// The values of `recipe` that can be written, and what of it cannot.
pub fn tone_settings(recipe: &EditRecipe) -> (ToneSettings, Vec<LeftOut>) {
    let recipe = recipe.clamped();
    let develop = recipe.develop;
    let settings = ToneSettings {
        exposure: recipe.exposure,
        contrast: recipe.contrast,
        highlights: develop.highlights,
        shadows: develop.shadows,
        whites: develop.whites,
        blacks: develop.blacks,
        vibrance: develop.vibrance,
        saturation: develop.saturation,
        curve: develop.curve,
        points: develop
            .curves
            .as_deref()
            .map(|curves| curves.all.clone())
            .filter(|all| !all.is_identity())
            .unwrap_or_default(),
        calibration: develop.calibration,
    };
    let channel_curves = develop.curves.as_deref().is_some_and(|curves| {
        [&curves.red, &curves.green, &curves.blue]
            .iter()
            .any(|curve| !curve.is_identity())
    });
    let locals = recipe.locals.as_deref();
    // `ai_noise` is never written: it names a picture this app made and stores, which no setting of another program can.
    let left_out = [
        (recipe.temperature != 0 || recipe.tint != 0, LeftOut::WhiteBalance),
        (recipe.raw.is_on(), LeftOut::SensorDevelopment),
        (recipe.crop.is_some(), LeftOut::Crop),
        (recipe.geometry.turns != 0, LeftOut::Turns),
        (recipe.geometry.straighten != 0, LeftOut::Straighten),
        (!recipe.geometry.perspective.is_neutral(), LeftOut::Perspective),
        (
            locals.is_some_and(|locals| locals.masks.iter().any(|mask| mask.on)),
            LeftOut::Masks,
        ),
        (
            locals.is_some_and(|locals| !locals.spots.is_empty() || locals.removals.iter().any(|removal| removal.on)),
            LeftOut::Spots,
        ),
        (channel_curves, LeftOut::ChannelCurves),
        (!develop.mix.is_neutral(), LeftOut::ColourMix),
        (develop.grading.changes_pixels(), LeftOut::ColourGrading),
        (develop.presence.clarity != 0, LeftOut::Clarity),
        (develop.presence.dehaze != 0, LeftOut::Dehaze),
        (develop.presence.texture != 0, LeftOut::Texture),
        (develop.detail.sharpen != 0, LeftOut::Sharpening),
        (
            develop.detail.noise_luminance != 0 || develop.detail.noise_color != 0,
            LeftOut::NoiseReduction,
        ),
        (develop.vignette.amount != 0, LeftOut::Vignette),
        (develop.grain.amount != 0, LeftOut::Grain),
        (!recipe.lens.is_neutral(), LeftOut::Lens),
    ]
    .into_iter()
    .filter_map(|(held, what)| held.then_some(what))
    .collect();
    (settings, left_out)
}

/// The settings of one document in the app's own form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsBlock {
    /// `(name, value)` of the settings namespace, sorted by name.
    values: Vec<(String, String)>,
    /// The points of the tone curve; empty without one.
    curve: Vec<String>,
}

impl SettingsBlock {
    /// `None` when every value is zero: there is nothing to write.
    pub fn of(settings: &ToneSettings) -> Option<Self> {
        if *settings == ToneSettings::default() {
            return None;
        }
        let mut values = vec![
            ("HasSettings".to_owned(), "True".to_owned()),
            ("ProcessVersion".to_owned(), PROCESS_VERSION.to_owned()),
        ];
        if settings.exposure != 0 {
            let sign = if settings.exposure < 0 { '-' } else { '+' };
            let size = settings.exposure.unsigned_abs();
            values.push((
                "Exposure2012".to_owned(),
                format!("{sign}{}.{:02}", size / 100, size % 100),
            ));
        }
        for (name, value) in [
            ("Contrast2012", settings.contrast),
            ("Highlights2012", settings.highlights),
            ("Shadows2012", settings.shadows),
            ("Whites2012", settings.whites),
            ("Blacks2012", settings.blacks),
            ("Vibrance", settings.vibrance),
            ("Saturation", settings.saturation),
        ] {
            if value != 0 {
                values.push((name.to_owned(), format!("{value:+}")));
            }
        }
        let calibration = settings.calibration;
        for (name, value) in [
            ("RedHue", calibration.red_hue),
            ("RedSaturation", calibration.red_saturation),
            ("GreenHue", calibration.green_hue),
            ("GreenSaturation", calibration.green_saturation),
            ("BlueHue", calibration.blue_hue),
            ("BlueSaturation", calibration.blue_saturation),
            ("ShadowTint", calibration.shadow_tint),
        ] {
            if value != 0 {
                values.push((name.to_owned(), format!("{value:+}")));
            }
        }
        let mut curve = Vec::new();
        if !settings.points.is_empty() {
            curve = free_points(&settings.points);
        } else if settings.curve != [0; 3] {
            curve = curve_points(settings.curve);
        }
        if !curve.is_empty() {
            values.push(("ToneCurveName2012".to_owned(), "Custom".to_owned()));
        }
        values.sort();
        Some(Self { values, curve })
    }

    /// What the mark holds.
    pub fn digest(&self) -> String {
        // U+0001 cannot occur in XML text, so no two blocks give the same bytes.
        let mut text = String::new();
        for (name, value) in &self.values {
            text.push_str(&format!("{name}\u{1}{value}\u{1}"));
        }
        text.push('\u{1}');
        for point in &self.curve {
            text.push_str(&format!("{point}\u{1}"));
        }
        sha256(text.as_bytes())
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect()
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

fn state_of<'a, 'input>(document: &'a Document<'input>, descriptions: &[Node<'a, 'input>]) -> SettingsState {
    let mut values: Vec<(String, String)> = Vec::new();
    let mut curve: Option<Vec<String>> = None;
    let mut marks: Vec<&str> = Vec::new();
    for node in document.descendants().filter(Node::is_element) {
        let top = descriptions.contains(&node);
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
            let ours = node.has_tag_name((NS_SETTINGS, CURVE))
                && node.parent().is_some_and(|parent| descriptions.contains(&parent));
            match curve_of(node).filter(|_| ours && curve.is_none()) {
                Some(points) => curve = Some(points),
                None => return SettingsState::Foreign,
            }
        }
    }
    if values.is_empty() && curve.is_none() {
        return SettingsState::Absent;
    }
    values.sort();
    let block = SettingsBlock {
        values,
        curve: curve.unwrap_or_default(),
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
    if block.curve.is_empty() {
        added.push_str("/>");
    } else {
        added.push_str(&format!(">{line}   <{PREFIX}:{CURVE}>{line}    <{prefix}:Seq>"));
        for point in &block.curve {
            added.push_str(&format!("{line}     <{prefix}:li>{}</{prefix}:li>", escape(point)));
        }
        added.push_str(&format!(
            "{line}    </{prefix}:Seq>{line}   </{PREFIX}:{CURVE}>{line}  </{prefix}:Description>"
        ));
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
