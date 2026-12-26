//! From what the camera wrote into a photo to a camera and a lens of the database.
//!
//! A lens must sit on the camera's mount or on one that mount takes; a compact's mount (its name starts with a lower
//! case letter) takes only its own lens. A name equal after the rules of `names` wins; else the entries that agree and
//! share the most words. A model code the camera writes rules out an entry with another code, and an entry without one
//! when the code is on a fitting entry. Numbers alone name no lens: two equal names without a word are a match only when the maker is
//! written. Several different names that are equally good are reported, never picked from. Entries of one maker are one
//! lens when their stored or their shown names are equal. They differ in the crop factor they were calibrated at: each
//! part of the correction comes from the largest one not above the camera's that has it, and one made on a sensor
//! smaller than the camera's is refused, as it says nothing about the outer part of the larger frame.

use super::database::{Camera, Lens, LensDatabase, same};
use super::names::{Signature, first_word, model_key};
use super::profile::LensProfile;

/// How much a calibration's crop factor may exceed the camera's: the data names one sensor size 1.5 to 1.534.
pub const CROP_TOLERANCE: f64 = 0.03;

/// Words of a compact's entry that stand for an accessory or a special distance.
const ACCESSORY: [&str; 3] = [", with", ", macro", ", at "];

/// What the app reads of a photo. Absent and empty values are the same.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PhotoLens<'a> {
    pub camera_maker: Option<&'a str>,
    pub camera_model: Option<&'a str>,
    pub lens: Option<&'a str>,
    /// In millimetres.
    pub focal_length: Option<f64>,
    /// As an f-number.
    pub aperture: Option<f64>,
    /// Of the subject in metres; far when absent.
    pub distance: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LensMatch {
    /// The lens name to show.
    pub name: String,
    pub camera_crop: f64,
    pub calibration_crop: f64,
    pub profile: LensProfile,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LensAnswer {
    Found(LensMatch),
    /// The lens data is not beside the program.
    NotInstalled,
    NoCamera,
    NoLens,
    /// Several lenses fit equally well.
    Ambiguous(Vec<String>),
    /// Only rectilinear lenses are corrected.
    NotRectilinear {
        name: String,
        kind: String,
    },
    /// The lens was only calibrated on a sensor smaller than the camera's.
    SmallerSensor {
        name: String,
        calibrated_crop: f64,
        camera_crop: f64,
    },
    NoCalibrationAtFocal {
        name: String,
    },
}

impl LensDatabase {
    /// The camera of these EXIF texts.
    pub fn find_camera(&self, maker: &str, model: &str) -> Option<&Camera> {
        let maker = first_word(maker);
        if maker.is_empty() {
            return None;
        }
        // The whole model first, then without the maker's name in front of it.
        [None, Some(maker.as_str())].into_iter().find_map(|without| {
            let wanted = model_key(model, without);
            if wanted.is_empty() {
                return None;
            }
            let mut found = self
                .cameras
                .iter()
                .filter(|camera| first_word(&camera.maker) == maker && model_key(&camera.model, without) == wanted);
            let first = found.next()?;
            if !first.variant {
                return Some(first);
            }
            Some(found.find(|camera| !camera.variant).unwrap_or(first))
        })
    }

    pub fn answer(&self, photo: &PhotoLens<'_>) -> LensAnswer {
        let camera = match (photo.camera_maker, photo.camera_model) {
            (Some(maker), Some(model)) => self.find_camera(maker, model),
            _ => None,
        };
        let Some(camera) = camera else {
            return LensAnswer::NoCamera;
        };
        let fitting = self.fitting(camera);
        let candidates = match named(camera, &fitting, photo.lens.unwrap_or_default()) {
            Ok(candidates) => candidates,
            Err(names) if names.len() > 1 => return LensAnswer::Ambiguous(names),
            Err(_) => return LensAnswer::NoLens,
        };
        choose(camera, candidates, photo)
    }

    /// The lenses that sit on `camera`.
    fn fitting(&self, camera: &Camera) -> Vec<&Lens> {
        let mut mounts: Vec<&str> = vec![&camera.mount];
        if !is_fixed(&camera.mount) {
            let taken = (self.mounts.iter())
                .filter(|mount| same(&mount.name, &camera.mount))
                .flat_map(|mount| mount.compat.iter());
            mounts.extend(taken.map(|name| &**name));
        }
        self.lenses
            .iter()
            .filter(|lens| {
                lens.mounts
                    .iter()
                    .any(|one| mounts.iter().any(|mount| same(one, mount)))
            })
            .collect()
    }
}

/// Of `fitting`, every entry of the one lens that `written` names; else the names that are equally good.
fn named<'a>(camera: &Camera, fitting: &[&'a Lens], written: &str) -> Result<Vec<&'a Lens>, Vec<String>> {
    let mut exact = Vec::new();
    let mut close: Vec<&Lens> = Vec::new();
    let mut most = 0;
    // Numbers agree but no word does: not enough to name a lens.
    let mut numbers_only = Vec::new();
    let codes = Signature::of(written, "");
    let codes = codes.codes();
    let carried = fitting
        .iter()
        .any(|lens| model_codes(lens).iter().any(|one| codes.contains(one)));
    for &lens in fitting {
        if !codes.is_empty() {
            let own = model_codes(lens);
            let other = if own.is_empty() {
                carried
            } else {
                !own.iter().any(|one| codes.contains(one))
            };
            if other {
                continue;
            }
        }
        let maker = first_word(&lens.maker);
        let photo = Signature::of(written, &maker);
        let maker_written = (written.split(|c: char| !c.is_alphabetic())).any(|word| word.to_lowercase() == maker);
        let mut shared: Option<usize> = None;
        for name in [Some(&lens.model), lens.english.as_ref()].into_iter().flatten() {
            let entry = Signature::of(name, &maker);
            let agreement = photo.agreement(&entry);
            if agreement.is_some_and(|count| count > 0 || maker_written) && photo.same_name(&entry) {
                exact.push(lens);
                break;
            }
            shared = shared.max(agreement);
        }
        match shared {
            Some(0) => numbers_only.push(lens),
            Some(count) if count > most => {
                most = count;
                close = vec![lens];
            }
            Some(count) if count == most => close.push(lens),
            _ => {}
        }
    }
    let mut chosen = if exact.is_empty() { close } else { exact };
    if chosen.is_empty() && is_fixed(&camera.mount) {
        // A compact writes no lens name, or one the database does not use.
        chosen = fitting.to_vec();
        let plain = |lens: &&Lens| !ACCESSORY.iter().any(|word| lens.model.contains(word));
        if chosen.iter().any(plain) {
            chosen.retain(plain);
        }
    }
    // The body's maker word is not part of a lens name: "Canon EF" on a Canon.
    let keys = |lens: &Lens| {
        let maker = first_word(&lens.maker);
        let stored = Signature::of(&lens.model, &maker);
        let shown = Signature::of(lens.shown_name(), &maker);
        (maker, stored, shown)
    };
    let same_lens = |one: &Lens, other: &Lens| {
        let (one, other) = (keys(one), keys(other));
        one.0 == other.0 && (one.1 == other.1 || one.2 == other.2)
    };
    let mut groups: Vec<&Lens> = Vec::new();
    for &lens in &chosen {
        if !groups.iter().any(|known| same_lens(known, lens)) {
            groups.push(lens);
        }
    }
    match groups.as_slice() {
        [_] => Ok((fitting.iter().copied())
            .filter(|lens| chosen.iter().any(|one| same_lens(one, lens)))
            .collect()),
        [] => {
            let mut names: Vec<String> = (numbers_only.iter()).map(|lens| lens.shown_name().to_owned()).collect();
            names.sort();
            names.dedup();
            Err(names)
        }
        _ => {
            let mut names: Vec<String> = groups.iter().map(|lens| lens.shown_name().to_owned()).collect();
            names.sort();
            Err(names)
        }
    }
}

/// The model codes in either name of `lens`.
fn model_codes(lens: &Lens) -> Vec<String> {
    [Some(&lens.model), lens.english.as_ref()]
        .into_iter()
        .flatten()
        .flat_map(|name| Signature::of(name, "").codes().to_vec())
        .collect()
}

/// A compact's own mount.
fn is_fixed(mount: &str) -> bool {
    mount.chars().next().is_some_and(char::is_lowercase)
}

/// The calibration to use among the entries of one lens.
fn choose(camera: &Camera, mut entries: Vec<&Lens>, photo: &PhotoLens<'_>) -> LensAnswer {
    let Some(first) = entries.first() else {
        return LensAnswer::NoLens;
    };
    let name = first.shown_name().to_owned();
    let kind = first.kind.clone();
    entries.retain(|lens| lens.is_rectilinear());
    if entries.is_empty() {
        return LensAnswer::NotRectilinear {
            name,
            kind: kind.map_or_else(String::new, String::from),
        };
    }
    let camera_crop = camera.crop_factor();
    let smallest = entries
        .iter()
        .map(|lens| lens.crop_factor())
        .fold(f64::INFINITY, f64::min);
    entries.retain(|lens| lens.crop_factor() <= camera_crop * (1.0 + CROP_TOLERANCE));
    if entries.is_empty() {
        return LensAnswer::SmallerSensor {
            name,
            calibrated_crop: smallest,
            camera_crop,
        };
    }
    entries.sort_by(|a, b| b.crop.total_cmp(&a.crop));
    // The first entry that has anything, filled up with the parts only later ones have.
    let mut merged: Option<(&Lens, LensProfile)> = None;
    for lens in entries {
        let Some(profile) = lens.profile(camera_crop, photo) else {
            continue;
        };
        match &mut merged {
            Some((_, known)) => known.fill_from(profile),
            None => merged = Some((lens, profile)),
        }
    }
    let Some((lens, profile)) = merged else {
        return LensAnswer::NoCalibrationAtFocal { name };
    };
    LensAnswer::Found(LensMatch {
        name: lens.shown_name().to_owned(),
        camera_crop,
        calibration_crop: lens.crop_factor(),
        profile,
    })
}
