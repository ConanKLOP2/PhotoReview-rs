//! Rust-only (no C# counterpart): the worker of the soft proof and of monitor colour management, and the types the
//! view model, the panel and the shell share for them.
//!
//! The colour engine and the Windows calls are behind [`LutBuilder`] and [`ProfileSource`]; the shell connects them.
//! A monitor without a profile, or with one that cannot be used, counts as sRGB.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use pr_core::settings::colour_settings::{ColourSettings, RenderingIntent};
use pr_imaging::display_lut::DisplayLut;

/// A window that shows photos; each has its own tables, as each can be on another monitor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColourWindow {
    Main,
    Second,
}

impl ColourWindow {
    pub const ALL: [Self; 2] = [Self::Main, Self::Second];

    pub const fn index(self) -> usize {
        match self {
            Self::Main => 0,
            Self::Second => 1,
        }
    }
}

/// What tells that a profile file was replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    pub length: u64,
    pub modified: Option<SystemTime>,
}

/// An installed profile that can be offered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileChoice {
    pub path: PathBuf,
    pub name: String,
}

/// The monitor of a window and its profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorProfile {
    /// Tells monitors apart; 0 when unknown.
    pub monitor: isize,
    pub path: Option<PathBuf>,
}

/// What a soft proof simulates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofRequest {
    pub profile: PathBuf,
    pub intent: RenderingIntent,
    pub black_point: bool,
    pub simulate_paper: bool,
    pub warn_gamut: bool,
}

/// Why a proof cannot be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofFault {
    Missing,
    Unreadable,
    Damaged,
    Unsupported,
}

/// What the system knows about profiles. Every call runs on a worker.
pub trait ProfileSource: Send + Sync {
    /// The monitor of the window `window` (an `HWND`).
    fn monitor_profile(&self, window: isize) -> MonitorProfile;

    /// `None` when there is no such file.
    fn stamp(&self, path: &Path) -> Option<FileStamp>;

    /// The display and output profiles installed in the system.
    fn profiles(&self) -> Vec<ProfileChoice>;
}

/// The colour engine. Both calls run on a worker.
pub trait LutBuilder: Send + Sync {
    /// sRGB to the monitor; `None` when nothing has to change.
    fn screen(&self, monitor: &Path) -> Result<Option<DisplayLut>, ProofFault>;

    /// sRGB to the proof target and on to the monitor (to sRGB without one).
    fn proof(&self, request: &ProofRequest, monitor: Option<&Path>) -> Result<DisplayLut, ProofFault>;
}

/// Where `colour-settings.json` is kept. Both calls run on a worker.
pub trait ColourStore: Send + Sync {
    fn load(&self) -> ColourSettings;

    fn save(&self, value: &ColourSettings) -> io::Result<()>;
}

/// What the shell connects.
#[derive(Clone)]
pub struct ProofDeps {
    pub source: Arc<dyn ProfileSource>,
    pub builder: Arc<dyn LutBuilder>,
    pub store: Arc<dyn ColourStore>,
}

impl fmt::Debug for ProofDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProofDeps").finish_non_exhaustive()
    }
}

/// Everything the tables of a window depend on: equal inputs give equal tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableInputs {
    monitor: isize,
    monitor_profile: Option<(PathBuf, Option<FileStamp>)>,
    manage: bool,
    proof: Option<(ProofRequest, Option<FileStamp>)>,
}

/// One request for the tables of a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableRequest {
    /// The `HWND`.
    pub window: isize,
    /// Photos are converted to the monitor profile also without a proof.
    pub manage: bool,
    pub proof: Option<ProofRequest>,
    /// The inputs of the tables the window has.
    pub current: Option<TableInputs>,
}

/// The tables of one window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ColourTables {
    /// For every picture that is not proofed.
    pub screen: Option<DisplayLut>,
    /// For the photos while the proof is on.
    pub proof: Option<DisplayLut>,
}

/// The answer to a [`TableRequest`].
#[derive(Debug)]
pub enum Built {
    /// Nothing the tables depend on has changed.
    Unchanged,
    New {
        inputs: TableInputs,
        tables: ColourTables,
        /// The proof that was asked for cannot be made.
        fault: Option<ProofFault>,
    },
}

/// Looks up the monitor and computes the tables.
pub fn build_tables(source: &dyn ProfileSource, builder: &dyn LutBuilder, request: &TableRequest) -> Built {
    let found = source.monitor_profile(request.window);
    let inputs = TableInputs {
        monitor: found.monitor,
        monitor_profile: found.path.map(|path| {
            let stamp = source.stamp(&path);
            (path, stamp)
        }),
        manage: request.manage,
        proof: request.proof.clone().map(|proof| {
            let stamp = source.stamp(&proof.profile);
            (proof, stamp)
        }),
    };
    if request.current.as_ref() == Some(&inputs) {
        return Built::Unchanged;
    }
    // The screen table is also made for a proof alone: it shows whether the monitor profile can be used.
    let (screen, monitor) = match &inputs.monitor_profile {
        Some((path, _)) => match builder.screen(path) {
            Ok(table) => (table, Some(path.as_path())),
            Err(_) => (None, None),
        },
        None => (None, None),
    };
    let mut fault = None;
    let proof = inputs
        .proof
        .as_ref()
        .and_then(|(proof, _)| match builder.proof(proof, monitor) {
            Ok(table) => Some(table),
            Err(error) => {
                fault = Some(error);
                None
            }
        });
    let tables = ColourTables {
        screen: screen.filter(|_| request.manage),
        proof,
    };
    Built::New { inputs, tables, fault }
}

/// What the "Proof" panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProofView {
    pub on: bool,
    /// The name of the chosen profile.
    pub profile: Option<String>,
    pub intent: RenderingIntent,
    pub black_point: bool,
    pub simulate_paper: bool,
    pub warn_gamut: bool,
    /// Monitor colour management is automatic.
    pub manage: bool,
}

/// What the menu and the panel ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofCommand {
    /// Proof on or off; without a chosen profile it asks for one.
    Toggle,
    /// Asks for a profile file.
    Choose,
    /// The installed profile of this number.
    Profile(usize),
    Intent(RenderingIntent),
    BlackPoint,
    Paper,
    Warning,
    /// Monitor management off or automatic.
    Monitor,
}
