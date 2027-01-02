//! Rust-only, no C# counterpart: soft proofing and monitor colour management. Its state, events and hooks;
//! `features` calls them.
//!
//! The shell tells which `HWND` shows photos ([`MainViewModel::proof_window_shown`]) and draws with
//! [`MainViewModel::proof_tables`]. The tables are computed on a worker, the newest request of a window wins. They
//! only change what is drawn: exports, prints, the histogram, thumbnails on disk and the AI tools never see them.

use std::fmt;
use std::path::{Path, PathBuf};

use pr_core::settings::colour_settings::{ColourSettings, MonitorManagement, RenderingIntent};

use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainProperty, MainViewModel};
use crate::coordinators::proof::{
    Built, ColourTables, ColourWindow, ProfileChoice, ProofCommand, ProofDeps, ProofFault, ProofRequest, ProofView,
    TableInputs, TableRequest, build_tables,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::proof_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

/// Start of every menu id of this feature.
const MENU_ID: &str = "Feature.Proof";
const WORKER: &str = "proof";
/// Installed profiles offered in the menu.
const MENU_PROFILES: usize = 40;
const INTENTS: [(RenderingIntent, &str); 4] = [
    (RenderingIntent::Perceptual, "Perceptual"),
    (RenderingIntent::Relative, "Relative"),
    (RenderingIntent::Saturation, "Saturation"),
    (RenderingIntent::Absolute, "Absolute"),
];

#[derive(Default)]
struct WindowColour {
    hwnd: Option<isize>,
    /// Of the newest request; older answers are dropped.
    revision: u64,
    tables: ColourTables,
    inputs: Option<TableInputs>,
}

#[derive(Default)]
pub(super) struct ProofState {
    deps: Option<ProofDeps>,
    loading: bool,
    /// The settings are read: the menu and the panel are there.
    ready: bool,
    settings: ColourSettings,
    /// What the file holds or is being written.
    saved: ColourSettings,
    saving: bool,
    profiles: Vec<ProfileChoice>,
    /// Never stored: every session starts without the proof.
    on: bool,
    /// The graphics device refused a table; nothing is converted until the user asks again.
    effect_failed: bool,
    windows: [WindowColour; 2],
    /// Table requests that have not answered.
    pending: usize,
}

impl ProofState {
    fn profile_name(&self) -> Option<String> {
        let path = Path::new(self.settings.proof_profile.as_deref()?);
        let installed = self.profiles.iter().find(|choice| choice.path == path);
        Some(installed.map_or_else(
            || path.file_stem().unwrap_or_default().to_string_lossy().into_owned(),
            |choice| choice.name.clone(),
        ))
    }

    fn manage(&self) -> bool {
        self.settings.monitor_management == MonitorManagement::Auto
    }

    fn request(&self) -> Option<ProofRequest> {
        let profile = self.settings.proof_profile.as_ref().filter(|_| self.on)?;
        Some(ProofRequest {
            profile: PathBuf::from(profile),
            intent: self.settings.intent,
            black_point: self.settings.black_point,
            simulate_paper: self.settings.simulate_paper,
            warn_gamut: self.settings.warn_gamut,
        })
    }

    /// The proof leaves the screen at once, not when the next tables arrive.
    fn drop_proof_tables(&mut self) {
        for window in &mut self.windows {
            window.tables.proof = None;
            window.inputs = None;
        }
    }
}

impl fmt::Debug for ProofState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProofState")
            .field("ready", &self.ready)
            .field("on", &self.on)
            .field("settings", &self.settings)
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum ProofEvent {
    Loaded {
        settings: ColourSettings,
        profiles: Vec<ProfileChoice>,
    },
    Built {
        window: ColourWindow,
        revision: u64,
        /// `None`: the worker failed.
        built: Option<Box<Built>>,
    },
    Saved(Result<(), String>),
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

/// A repaint that also writes the status line again, as the badge is part of it.
fn repaint_status() -> ChangeSet {
    let mut changes = ChangeSet::of(MainProperty::StatusText);
    changes.features = true;
    changes
}

fn item(id: String, kind: MenuItemKind, text: String, checked: bool, children: Vec<MenuItemModel>) -> MenuItemModel {
    MenuItemModel {
        id,
        kind,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: true,
        is_checked: checked,
        children,
    }
}

fn toggle(name: &str, text: String, checked: bool) -> MenuItemModel {
    item(
        format!("{MENU_ID}.{name}"),
        MenuItemKind::Toggle,
        text,
        checked,
        Vec::new(),
    )
}

impl MainViewModel {
    /// Connects the colour engine. Nothing is read before [`Self::proof_window_shown`].
    pub fn set_proof_deps(&mut self, deps: ProofDeps) {
        self.features.proof.deps = Some(deps);
    }

    /// The window `hwnd` shows photos, was activated or may be on another monitor now.
    pub fn proof_window_shown(&mut self, window: ColourWindow, hwnd: isize) -> ChangeSet {
        let state = &mut self.features.proof;
        state.windows[window.index()].hwnd = Some(hwnd);
        if self.basic_mode() {
            return ChangeSet::default();
        }
        let state = &mut self.features.proof;
        if state.ready {
            return self.request_tables(window);
        }
        self.load_proof_settings();
        ChangeSet::default()
    }

    /// The window is gone.
    pub fn proof_window_closed(&mut self, window: ColourWindow) {
        let slot = &mut self.features.proof.windows[window.index()];
        let revision = slot.revision.wrapping_add(1);
        *slot = WindowColour {
            revision,
            ..WindowColour::default()
        };
    }

    /// Basic mode changed: the windows drop their conversion, or get it back.
    pub(super) fn proof_follow_basic_mode(&mut self) -> ChangeSet {
        let state = &self.features.proof;
        if !self.basic_mode() && !state.ready && state.windows.iter().any(|window| window.hwnd.is_some()) {
            self.load_proof_settings();
            return ChangeSet::default();
        }
        self.proof_refresh()
    }

    /// Asks again for every window: a changed Windows profile sends no reliable message.
    pub fn proof_refresh(&mut self) -> ChangeSet {
        let mut changes = ChangeSet::default();
        for window in ColourWindow::ALL {
            changes.merge(self.request_tables(window));
        }
        changes
    }

    /// What `window` draws with now.
    pub fn proof_tables(&self, window: ColourWindow) -> ColourTables {
        self.features.proof.windows[window.index()].tables.clone()
    }

    /// The graphics device could not apply a table.
    pub fn proof_effect_failed(&mut self) -> ChangeSet {
        let state = &mut self.features.proof;
        if state.effect_failed {
            return ChangeSet::default();
        }
        state.effect_failed = true;
        state.on = false;
        for window in &mut state.windows {
            window.revision = window.revision.wrapping_add(1);
            window.tables = ColourTables::default();
            window.inputs = None;
        }
        let text = texts::effect_failed(&self.language());
        let mut changes = self.set_failure_status(&text);
        changes.merge(repaint_status());
        changes
    }

    /// What the panel shows; `None` before the settings are read.
    pub fn proof_view(&self) -> Option<ProofView> {
        let state = &self.features.proof;
        state.ready.then(|| ProofView {
            on: state.on,
            profile: state.profile_name(),
            intent: state.settings.intent,
            black_point: state.settings.black_point,
            simulate_paper: state.settings.simulate_paper,
            warn_gamut: state.settings.warn_gamut,
            manage: state.manage(),
        })
    }

    /// Runs a command of the menu or the panel.
    pub fn proof_command(&mut self, command: ProofCommand) -> ChangeSet {
        if !self.features.proof.ready || self.is_closed {
            return ChangeSet::default();
        }
        // The user asks again: the device gets another try.
        self.features.proof.effect_failed = false;
        match command {
            ProofCommand::Toggle => {
                if !self.features.proof.on && self.features.proof.settings.proof_profile.is_none() {
                    return self.choose_proof_profile();
                }
                self.features.proof.on = !self.features.proof.on;
            }
            ProofCommand::Choose => return self.choose_proof_profile(),
            ProofCommand::Profile(number) => {
                let state = &mut self.features.proof;
                let Some(choice) = state.profiles.get(number) else {
                    return ChangeSet::default();
                };
                state.settings.proof_profile = Some(choice.path.to_string_lossy().into_owned());
                state.on = true;
            }
            ProofCommand::Intent(intent) => self.features.proof.settings.intent = intent,
            ProofCommand::BlackPoint => {
                let settings = &mut self.features.proof.settings;
                settings.black_point = !settings.black_point;
            }
            ProofCommand::Paper => {
                let settings = &mut self.features.proof.settings;
                settings.simulate_paper = !settings.simulate_paper;
            }
            ProofCommand::Warning => {
                let settings = &mut self.features.proof.settings;
                settings.warn_gamut = !settings.warn_gamut;
            }
            ProofCommand::Monitor => {
                let settings = &mut self.features.proof.settings;
                settings.monitor_management = match settings.monitor_management {
                    MonitorManagement::Off => MonitorManagement::Auto,
                    MonitorManagement::Auto => MonitorManagement::Off,
                };
            }
        }
        self.proof_changed()
    }

    fn choose_proof_profile(&mut self) -> ChangeSet {
        let title = texts::choose_title(&self.language());
        let mut changes = self.slideshow_stop_for_dialog();
        let Some(picked) = self.dialog_service.pick_file(&title, "icc;*.icm") else {
            return changes;
        };
        let state = &mut self.features.proof;
        state.settings.proof_profile = Some(picked.to_string_lossy().into_owned());
        state.on = true;
        changes.merge(self.proof_changed());
        changes
    }

    fn proof_changed(&mut self) -> ChangeSet {
        if !self.features.proof.on {
            self.features.proof.drop_proof_tables();
        }
        self.save_proof_settings();
        let mut changes = self.proof_refresh();
        changes.merge(repaint_status());
        changes
    }

    fn load_proof_settings(&mut self) {
        let state = &mut self.features.proof;
        let Some(deps) = state.deps.clone() else {
            return;
        };
        if self.is_closed || state.loading || state.ready {
            return;
        }
        state.loading = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let settings = catch_job(|| deps.store.load(), |_| ColourSettings::default());
                let profiles = catch_job(|| deps.source.profiles(), |_| Vec::new());
                let event = ProofEvent::Loaded { settings, profiles };
                inbox.send(MainEvent::Feature(FeatureEvent::Proof(event)));
            }),
        );
    }

    /// Writes the settings, one write at a time; the latest value wins.
    fn save_proof_settings(&mut self) {
        let state = &mut self.features.proof;
        let Some(deps) = state.deps.clone() else {
            return;
        };
        if state.saving || state.settings == state.saved {
            return;
        }
        state.saving = true;
        state.saved = state.settings.clone();
        let value = state.settings.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let outcome = catch_job(|| deps.store.save(&value).map_err(|error| error.to_string()), Err);
                inbox.send(MainEvent::Feature(FeatureEvent::Proof(ProofEvent::Saved(outcome))));
            }),
        );
    }

    fn request_tables(&mut self, window: ColourWindow) -> ChangeSet {
        // Basic mode draws every window unconverted; the stored settings stay.
        let basic = self.basic_mode();
        let state = &mut self.features.proof;
        let Some(deps) = state.deps.clone() else {
            return ChangeSet::default();
        };
        if self.is_closed || !state.ready {
            return ChangeSet::default();
        }
        let manage = !basic && state.manage() && !state.effect_failed;
        let proof = state.request().filter(|_| !basic);
        let slot = &mut state.windows[window.index()];
        let Some(hwnd) = slot.hwnd else {
            return ChangeSet::default();
        };
        slot.revision = slot.revision.wrapping_add(1);
        // Nothing is converted: the monitor is not even asked about.
        if !manage && proof.is_none() {
            slot.inputs = None;
            if slot.tables == ColourTables::default() {
                return ChangeSet::default();
            }
            slot.tables = ColourTables::default();
            return repaint();
        }
        let request = TableRequest {
            window: hwnd,
            manage,
            proof,
            current: slot.inputs.clone(),
        };
        let revision = slot.revision;
        state.pending = state.pending.saturating_add(1);
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let built = catch_job(
                    || Some(Box::new(build_tables(&*deps.source, &*deps.builder, &request))),
                    |_| None,
                );
                let event = ProofEvent::Built {
                    window,
                    revision,
                    built,
                };
                inbox.send(MainEvent::Feature(FeatureEvent::Proof(event)));
            }),
        );
        ChangeSet::default()
    }

    fn take_tables(&mut self, window: ColourWindow, revision: u64, built: Option<Built>) -> ChangeSet {
        let state = &mut self.features.proof;
        state.pending = state.pending.saturating_sub(1);
        let slot = &mut state.windows[window.index()];
        if self.is_closed || slot.revision != revision {
            return ChangeSet::default();
        }
        let (inputs, tables, fault) = match built {
            Some(Built::Unchanged) => return ChangeSet::default(),
            Some(Built::New { inputs, tables, fault }) => (Some(inputs), tables, fault),
            None => (
                None,
                ColourTables::default(),
                state.on.then_some(ProofFault::Unsupported),
            ),
        };
        slot.tables = tables;
        slot.inputs = inputs;
        let Some(fault) = fault else {
            return repaint();
        };
        state.on = false;
        state.drop_proof_tables();
        let text = texts::fault(&self.language(), fault);
        let mut changes = self.set_failure_status(&text);
        // New revisions: an answer still under way must not bring the proof back.
        changes.merge(self.proof_refresh());
        changes.merge(repaint_status());
        changes
    }

    /// The status line with the badge of the proof.
    pub(super) fn proof_badged(&self, line: String) -> String {
        let state = &self.features.proof;
        // Basic mode draws unconverted, so it names no proof; the badge returns with the conversion.
        let Some(name) = state.profile_name().filter(|_| state.on && !self.basic_mode()) else {
            return line;
        };
        let badge = texts::badge(&self.language(), &name);
        if line.is_empty() {
            badge
        } else {
            format!("{line} · {badge}")
        }
    }

    pub(super) fn proof_idle(&self) -> bool {
        let state = &self.features.proof;
        !state.loading && !state.saving && state.pending == 0
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn proof_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `proof_heavy` stays true until it has cleaned up.
    pub(super) fn proof_stop_job(&self) {}

    pub(super) fn proof_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.proof;
        if !state.ready {
            return Vec::new();
        }
        let code = self.language();
        let settings = &state.settings;
        let mut entries = vec![
            toggle("Toggle", texts::proof_on(&code), state.on),
            item(
                format!("{MENU_ID}.Choose"),
                MenuItemKind::Command,
                texts::choose(&code),
                false,
                Vec::new(),
            ),
        ];
        if !state.profiles.is_empty() {
            let chosen = settings.proof_profile.as_deref().map(Path::new);
            let profiles = state
                .profiles
                .iter()
                .take(MENU_PROFILES)
                .enumerate()
                .map(|(number, choice)| {
                    toggle(
                        &format!("Profile.{number}"),
                        choice.name.clone(),
                        chosen == Some(choice.path.as_path()),
                    )
                })
                .collect();
            entries.push(item(
                format!("{MENU_ID}.Profiles"),
                MenuItemKind::Submenu,
                texts::installed(&code),
                false,
                profiles,
            ));
        }
        let intents = INTENTS
            .iter()
            .map(|&(intent, name)| {
                toggle(
                    &format!("Intent.{name}"),
                    texts::intent(&code, intent),
                    settings.intent == intent,
                )
            })
            .collect();
        entries.push(item(
            format!("{MENU_ID}.Intent"),
            MenuItemKind::Submenu,
            texts::intent_title(&code),
            false,
            intents,
        ));
        entries.push(toggle("BlackPoint", texts::black_point(&code), settings.black_point));
        entries.push(toggle("Paper", texts::paper(&code), settings.simulate_paper));
        entries.push(toggle("Warning", texts::warning(&code), settings.warn_gamut));
        entries.push(toggle("Monitor", texts::monitor(&code), state.manage()));
        vec![item(
            MENU_ID.to_owned(),
            MenuItemKind::Submenu,
            texts::menu(&code),
            false,
            entries,
        )]
    }

    pub(super) fn proof_action(&mut self, id: &str) -> ChangeSet {
        let Some(name) = id.strip_prefix(MENU_ID).and_then(|rest| rest.strip_prefix('.')) else {
            return ChangeSet::default();
        };
        let command = match name {
            "Toggle" => Some(ProofCommand::Toggle),
            "Choose" => Some(ProofCommand::Choose),
            "BlackPoint" => Some(ProofCommand::BlackPoint),
            "Paper" => Some(ProofCommand::Paper),
            "Warning" => Some(ProofCommand::Warning),
            "Monitor" => Some(ProofCommand::Monitor),
            _ => match name.split_once('.') {
                Some(("Profile", number)) => number.parse().ok().map(ProofCommand::Profile),
                Some(("Intent", wanted)) => INTENTS
                    .iter()
                    .find(|(_, known)| *known == wanted)
                    .map(|&(intent, _)| ProofCommand::Intent(intent)),
                _ => None,
            },
        };
        command.map_or_else(ChangeSet::default, |command| self.proof_command(command))
    }

    pub(super) fn proof_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn proof_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn proof_event(&mut self, event: ProofEvent) -> ChangeSet {
        match event {
            ProofEvent::Loaded { settings, profiles } => {
                let state = &mut self.features.proof;
                state.loading = false;
                if self.is_closed {
                    return ChangeSet::default();
                }
                state.ready = true;
                state.saved = settings.clone();
                state.settings = settings;
                state.profiles = profiles;
                let mut changes = self.proof_refresh();
                changes.merge(repaint());
                changes
            }
            ProofEvent::Built {
                window,
                revision,
                built,
            } => self.take_tables(window, revision, built.map(|built| *built)),
            ProofEvent::Saved(outcome) => {
                self.features.proof.saving = false;
                if let Err(reason) = outcome {
                    self.log
                        .error(&format!("The colour settings were not saved: {reason}"), None);
                }
                self.save_proof_settings();
                ChangeSet::default()
            }
        }
    }

    pub(super) fn proof_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn proof_source_left(&mut self) {}

    pub(super) fn proof_close(&mut self) {
        for window in ColourWindow::ALL {
            self.proof_window_closed(window);
        }
    }

    /// Esc: true when this call stopped something.
    pub(super) fn proof_cancel(&mut self) -> bool {
        false
    }
}
