//! Connects soft proofing to what it needs from the services: Little CMS, the Windows monitor profiles and
//! `colour-settings.json`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::coordinators::proof::{
    ColourStore, FileStamp, LutBuilder, MonitorProfile, ProfileChoice, ProfileSource, ProofDeps, ProofFault,
    ProofRequest,
};
use pr_app::viewmodels::main::MainViewModel;
use pr_colour::{ColourError, ProofSpec, build_proof, build_screen, profiles};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::colour_settings::{self, ColourSettings};
use pr_imaging::display_lut::DisplayLut;
use pr_platform_win::display_profile;

use crate::composition::registry::SharedServices;

struct FileColourStore {
    path: PathBuf,
}

impl ColourStore for FileColourStore {
    fn load(&self) -> ColourSettings {
        colour_settings::load(&PhysicalFileSystem, &self.path)
    }

    fn save(&self, value: &ColourSettings) -> io::Result<()> {
        colour_settings::save(&PhysicalFileSystem, &self.path, value)
    }
}

struct WindowsProfiles;

impl ProfileSource for WindowsProfiles {
    fn monitor_profile(&self, window: isize) -> MonitorProfile {
        let (monitor, path) = display_profile::profile_of(window);
        MonitorProfile { monitor, path }
    }

    fn stamp(&self, path: &Path) -> Option<FileStamp> {
        let data = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            length: data.len(),
            modified: data.modified().ok(),
        })
    }

    fn profiles(&self) -> Vec<ProfileChoice> {
        display_profile::colour_folder().map_or_else(Vec::new, |folder| installed(&folder))
    }
}

/// The usable profiles of `folder`, by name.
fn installed(folder: &Path) -> Vec<ProfileChoice> {
    let Ok(list) = profiles::list(folder) else {
        return Vec::new();
    };
    let mut choices: Vec<ProfileChoice> = list
        .profiles
        .into_iter()
        .map(|info| ProfileChoice {
            path: info.path,
            name: info.name,
        })
        .collect();
    choices.sort_by_cached_key(|choice| choice.name.to_lowercase());
    choices
}

fn fault(error: &ColourError) -> ProofFault {
    match error {
        ColourError::Unreadable(error) if error.kind() == io::ErrorKind::NotFound => ProofFault::Missing,
        ColourError::Unreadable(_) => ProofFault::Unreadable,
        ColourError::TooLarge | ColourError::Damaged => ProofFault::Damaged,
        ColourError::WrongClass | ColourError::WrongSpace | ColourError::Transform => ProofFault::Unsupported,
    }
}

struct LittleCms;

impl LutBuilder for LittleCms {
    fn screen(&self, monitor: &Path) -> Result<Option<DisplayLut>, ProofFault> {
        let data = profiles::read(monitor).map_err(|error| fault(&error))?;
        build_screen(Some(&data)).map_err(|error| fault(&error))
    }

    fn proof(&self, request: &ProofRequest, monitor: Option<&Path>) -> Result<DisplayLut, ProofFault> {
        let spec = ProofSpec {
            profile: profiles::read(&request.profile).map_err(|error| fault(&error))?,
            intent: request.intent,
            black_point: request.black_point,
            simulate_paper: request.simulate_paper,
            warn_gamut: request.warn_gamut,
        };
        // A monitor profile that went away since `screen` read it counts as sRGB.
        let monitor = monitor.and_then(|path| profiles::read(path).ok());
        build_proof(&spec, monitor.as_deref()).map_err(|error| fault(&error))
    }
}

/// Gives the view model the colour engine. Nothing is read until the shell names a window that shows photos.
pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_proof_deps(ProofDeps {
        source: Arc::new(WindowsProfiles),
        builder: Arc::new(LittleCms),
        store: Arc::new(FileColourStore {
            path: services.paths().colour_settings_file(),
        }),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use pr_core::settings::colour_settings::RenderingIntent;
    use pr_test_support::TempRoot;

    #[test]
    fn a_missing_and_a_damaged_profile_are_told_apart() {
        let root = TempRoot::new("proof-faults");
        let damaged = root.path().join("damaged.icc");
        std::fs::write(&damaged, b"not a profile").unwrap();
        let request = |profile: PathBuf| ProofRequest {
            profile,
            intent: RenderingIntent::Relative,
            black_point: true,
            simulate_paper: false,
            warn_gamut: false,
        };
        assert_eq!(
            LittleCms.proof(&request(root.path().join("gone.icc")), None),
            Err(ProofFault::Missing)
        );
        assert_eq!(
            LittleCms.proof(&request(damaged.clone()), None),
            Err(ProofFault::Damaged)
        );
        assert_eq!(LittleCms.screen(&damaged), Err(ProofFault::Damaged));
        assert!(installed(root.path()).is_empty());
        assert_eq!(WindowsProfiles.stamp(&damaged).map(|stamp| stamp.length), Some(13));
    }
}
