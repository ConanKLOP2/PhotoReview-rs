//! Soft proofing and monitor colour management in the real view model over a fake colour engine and fake monitors.
//! Rust-only, no C# counterpart. A table built by the fake says in its first point what it was built from.

use crate::support;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::input::feature_keys::FeatureKey;
use pr_app::viewmodels::main::{SlideTimer, SlideshowSettings, SlideshowStore, WorkspaceStore};

use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::proof::{
    ColourStore, ColourTables, ColourWindow, FileStamp, LutBuilder, MonitorProfile, ProfileChoice, ProfileSource,
    ProofCommand, ProofDeps, ProofFault, ProofRequest, ProofView,
};
use pr_app::input::primitives::RectD;
use pr_app::localization::proof_texts;
use pr_app::menus::model::MenuItemModel;
use pr_app::workspace::builder::{CHAR_WIDTH, PanelBuilder};
use pr_app::workspace::layout::PANEL_WIDTH;
use pr_app::workspace::panels::{PanelKind, proof};
use pr_app::workspace::scene::ItemKind;
use pr_core::settings::colour_settings::{ColourSettings, MonitorManagement, RenderingIntent};
use pr_core::settings::workspace_settings::WorkspaceSettings;
use pr_core::sync::CancelToken;
use pr_imaging::display_lut::DisplayLut;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const MAIN: isize = 11;
const SECOND: isize = 22;

/// The monitor of each window, and the files that are gone.
#[derive(Default)]
struct Machine {
    monitors: Mutex<HashMap<isize, u8>>,
    missing: Mutex<HashSet<PathBuf>>,
    asked: AtomicUsize,
    proofs: AtomicUsize,
    /// The monitor no proof can be made for; 0 is none.
    refused: AtomicUsize,
}

impl Machine {
    fn put(&self, window: isize, monitor: u8) {
        lock(&self.monitors).insert(window, monitor);
    }

    fn gone(&self, path: &str) -> bool {
        lock(&self.missing).contains(Path::new(path))
    }
}

struct Source(Arc<Machine>);

impl ProfileSource for Source {
    fn monitor_profile(&self, window: isize) -> MonitorProfile {
        self.0.asked.fetch_add(1, Ordering::SeqCst);
        let monitor = lock(&self.0.monitors).get(&window).copied().unwrap_or(0);
        MonitorProfile {
            monitor: isize::from(monitor),
            path: (monitor != 0).then(|| PathBuf::from(format!("monitor{monitor}.icc"))),
        }
    }

    fn stamp(&self, path: &Path) -> Option<FileStamp> {
        (!lock(&self.0.missing).contains(path)).then_some(FileStamp {
            length: 1,
            modified: None,
        })
    }

    fn profiles(&self) -> Vec<ProfileChoice> {
        vec![ProfileChoice {
            path: PathBuf::from("paper.icc"),
            name: "Matte paper".to_owned(),
        }]
    }
}

/// The number in the name of a fake monitor profile.
fn monitor_number(path: &Path) -> u8 {
    let name = path.to_string_lossy();
    name.chars().find_map(|c| c.to_digit(10)).map_or(0, |d| d as u8)
}

fn table(value: [u8; 3]) -> DisplayLut {
    DisplayLut::from_rgb(2, &[value; 8]).expect("table")
}

fn intent_code(intent: RenderingIntent) -> u8 {
    match intent {
        RenderingIntent::Perceptual => 1,
        RenderingIntent::Relative => 2,
        RenderingIntent::Saturation => 3,
        RenderingIntent::Absolute => 4,
    }
}

struct Builder(Arc<Machine>);

impl LutBuilder for Builder {
    fn screen(&self, monitor: &Path) -> Result<Option<DisplayLut>, ProofFault> {
        Ok(Some(table([monitor_number(monitor), 0, 0])))
    }

    fn proof(&self, request: &ProofRequest, monitor: Option<&Path>) -> Result<DisplayLut, ProofFault> {
        self.0.proofs.fetch_add(1, Ordering::SeqCst);
        if self.0.gone(&request.profile.to_string_lossy()) {
            return Err(ProofFault::Missing);
        }
        let refused = self.0.refused.load(Ordering::SeqCst);
        if monitor.is_some_and(|path| usize::from(monitor_number(path)) == refused) {
            return Err(ProofFault::Unsupported);
        }
        Ok(table([
            monitor.map_or(0, monitor_number),
            intent_code(request.intent),
            1,
        ]))
    }
}

#[derive(Default)]
struct Store(Mutex<ColourSettings>);

impl ColourStore for Store {
    fn load(&self) -> ColourSettings {
        lock(&self.0).clone()
    }

    fn save(&self, value: &ColourSettings) -> io::Result<()> {
        *lock(&self.0) = value.clone();
        Ok(())
    }
}

/// What the first point of a table holds.
fn says(table: &Option<DisplayLut>) -> Option<[u8; 3]> {
    table.as_ref().map(|table| table.apply([0, 0, 0]))
}

struct Rig {
    env: MainEnv,
    machine: Arc<Machine>,
    store: Arc<Store>,
}

impl Rig {
    /// The main window on monitor 1, with `settings` in the file.
    fn new(settings: ColourSettings) -> Self {
        let mut env = MainEnv::new();
        let machine = Arc::new(Machine::default());
        machine.put(MAIN, 1);
        machine.put(SECOND, 2);
        let store = Arc::new(Store(Mutex::new(settings)));
        env.vm.set_proof_deps(ProofDeps {
            source: Arc::new(Source(Arc::clone(&machine))),
            builder: Arc::new(Builder(Arc::clone(&machine))),
            store: store.clone(),
        });
        env.vm.proof_window_shown(ColourWindow::Main, MAIN);
        env.settle();
        Self { env, machine, store }
    }

    fn run(&mut self, command: ProofCommand) {
        self.env.vm.proof_command(command);
        self.env.settle();
    }

    fn tables(&self) -> ColourTables {
        self.env.vm.proof_tables(ColourWindow::Main)
    }

    fn view(&self) -> ProofView {
        self.env.vm.proof_view().expect("view")
    }
}

fn with_profile(management: MonitorManagement) -> ColourSettings {
    ColourSettings {
        monitor_management: management,
        proof_profile: Some("paper.icc".to_owned()),
        ..ColourSettings::default()
    }
}

#[test]
fn nothing_is_asked_about_monitors_while_nothing_is_converted() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Off));
    rig.env.vm.proof_refresh();
    rig.env.settle();

    assert_eq!(rig.machine.asked.load(Ordering::SeqCst), 0);
    assert_eq!(rig.tables(), ColourTables::default());
    assert!(!rig.view().on, "every session starts without the proof");
}

#[test]
fn a_proof_with_management_off_still_goes_to_the_monitor_profile() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Off));

    rig.run(ProofCommand::Toggle);

    assert_eq!(says(&rig.tables().proof), Some([1, 2, 1]));
    assert_eq!(says(&rig.tables().screen), None);

    rig.run(ProofCommand::Toggle);
    assert_eq!(rig.tables(), ColourTables::default());
}

#[test]
fn each_window_has_the_tables_of_its_own_monitor() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.env.vm.proof_window_shown(ColourWindow::Second, SECOND);
    rig.env.settle();
    rig.run(ProofCommand::Toggle);

    let second = rig.env.vm.proof_tables(ColourWindow::Second);
    assert_eq!(says(&rig.tables().screen), Some([1, 0, 0]));
    assert_eq!(says(&rig.tables().proof), Some([1, 2, 1]));
    assert_eq!(says(&second.screen), Some([2, 0, 0]));
    assert_eq!(says(&second.proof), Some([2, 2, 1]));

    rig.env.vm.proof_window_closed(ColourWindow::Second);
    assert_eq!(rig.env.vm.proof_tables(ColourWindow::Second), ColourTables::default());
}

#[test]
fn a_window_moved_to_another_monitor_gets_its_table_and_an_unchanged_one_keeps_it() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.run(ProofCommand::Toggle);
    let built = rig.machine.proofs.load(Ordering::SeqCst);

    rig.env.vm.proof_refresh();
    rig.env.settle();
    assert_eq!(rig.machine.proofs.load(Ordering::SeqCst), built, "nothing changed");

    rig.machine.put(MAIN, 3);
    rig.env.vm.proof_window_shown(ColourWindow::Main, MAIN);
    rig.env.settle();
    assert_eq!(says(&rig.tables().screen), Some([3, 0, 0]));
    assert_eq!(says(&rig.tables().proof), Some([3, 2, 1]));
}

#[test]
fn the_newest_request_wins_also_when_it_answers_first() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Off));
    // Queued: the tables of the relative intent.
    rig.env.vm.proof_command(ProofCommand::Toggle);
    // Queued: the write of the settings, then the tables of the perceptual intent.
    rig.env
        .vm
        .proof_command(ProofCommand::Intent(RenderingIntent::Perceptual));
    assert_eq!(rig.env.runner.pending(), 3);

    assert!(rig.env.runner.run_at(2));
    assert!(rig.env.runner.run_at(0));
    rig.env.settle();

    assert_eq!(says(&rig.tables().proof), Some([1, 1, 1]));
    assert_eq!(lock(&rig.store.0).intent, RenderingIntent::Perceptual);
}

#[test]
fn a_deleted_profile_switches_the_proof_off_and_says_why() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.run(ProofCommand::Toggle);
    assert!(rig.env.vm.status_text().contains("Proof: Matte paper"));

    lock(&rig.machine.missing).insert(PathBuf::from("paper.icc"));
    rig.env.vm.proof_refresh();
    rig.env.settle();

    assert!(!rig.view().on);
    assert_eq!(rig.tables().proof, None);
    assert_eq!(says(&rig.tables().screen), Some([1, 0, 0]), "management stays");
    let status = rig.env.vm.status_text();
    assert!(
        status.contains(&proof_texts::fault("en", ProofFault::Missing)),
        "{status}"
    );
    assert!(!status.contains("Matte paper"), "{status}");

    // Asking again says so again instead of a proof that shows nothing.
    rig.run(ProofCommand::Toggle);
    assert!(!rig.view().on);
}

#[test]
fn a_fault_of_one_window_drops_the_proof_still_under_way_for_the_other() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.env.vm.proof_window_shown(ColourWindow::Second, SECOND);
    rig.env.settle();
    rig.machine.refused.store(1, Ordering::SeqCst);
    // Queued: the proof of the main window, then that of the second.
    rig.env.vm.proof_command(ProofCommand::Toggle);
    assert_eq!(rig.env.runner.pending(), 2);

    assert!(rig.env.runner.run_at(0));
    assert!(rig.env.runner.run_at(0));
    rig.env.vm.pump();

    assert!(!rig.view().on);
    assert_eq!(rig.env.vm.proof_tables(ColourWindow::Second).proof, None);
    rig.env.settle();
    let second = rig.env.vm.proof_tables(ColourWindow::Second);
    assert_eq!(second.proof, None);
    assert_eq!(says(&second.screen), Some([2, 0, 0]));
}

#[test]
fn a_refused_table_turns_the_conversion_off_until_the_user_asks_again() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.run(ProofCommand::Toggle);

    rig.env.vm.proof_effect_failed();
    assert_eq!(rig.tables(), ColourTables::default());
    assert!(!rig.view().on);
    assert!(rig.env.vm.status_text().contains(&proof_texts::effect_failed("en")));
    rig.env.vm.proof_refresh();
    rig.env.settle();
    assert_eq!(rig.tables(), ColourTables::default());

    rig.run(ProofCommand::Toggle);
    assert_eq!(says(&rig.tables().proof), Some([1, 2, 1]));
}

#[test]
fn a_profile_file_of_the_picker_is_chosen_stored_and_shown() {
    let mut rig = Rig::new(ColourSettings::default());

    // Without a profile the switch asks for one; a cancelled picker changes nothing.
    rig.run(ProofCommand::Toggle);
    assert!(!rig.view().on);

    let picked = PathBuf::from("folder").join("glossy.icm");
    *lock(&rig.env.dialog.picked_file) = Some(picked.clone());
    rig.run(ProofCommand::Toggle);

    assert!(rig.view().on);
    assert_eq!(rig.view().profile.as_deref(), Some("glossy"));
    let stored = lock(&rig.store.0).proof_profile.clone();
    assert_eq!(stored, Some(picked.to_string_lossy().into_owned()));
}

fn child<'a>(items: &'a [MenuItemModel], id: &str) -> &'a MenuItemModel {
    items.iter().find(|item| item.id == id).expect(id)
}

#[test]
fn the_menu_entry_is_there_in_both_languages_and_runs_its_commands() {
    let mut rig = Rig::new(ColourSettings::default());
    for (vietnamese, title) in [(false, "Soft proof"), (true, "Xem thử bản in")] {
        rig.env.format.use_language(vietnamese);
        let menu = rig.env.vm.feature_menu();
        let tools = child(&menu, "Feature");
        assert_eq!(child(&tools.children, "Feature.Proof").text, title);
    }

    rig.env.vm.apply_feature("Feature.Proof.Profile.0");
    rig.env.vm.apply_feature("Feature.Proof.Intent.Saturation");
    rig.env.vm.apply_feature("Feature.Proof.Paper");
    rig.env.vm.apply_feature("Feature.Proof.Monitor");
    rig.env.settle();

    let view = rig.view();
    assert!(view.on && view.simulate_paper && view.manage);
    assert_eq!(view.intent, RenderingIntent::Saturation);
    assert_eq!(view.profile.as_deref(), Some("Matte paper"));
    assert_eq!(says(&rig.tables().proof), Some([1, 3, 1]));
}

#[test]
fn the_panel_fits_its_column_in_both_languages() {
    let view = ProofView {
        on: true,
        profile: Some("A very long name of a profile of a printer and its glossy paper".to_owned()),
        intent: RenderingIntent::Relative,
        black_point: true,
        simulate_paper: false,
        warn_gamut: false,
        manage: true,
    };
    for language in ["en", "vi"] {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: PANEL_WIDTH,
            height: 2000.0,
        };
        let mut out = PanelBuilder::new(PanelKind::Proof.owner(), area, language);
        proof::build(
            &proof::Snapshot {
                view: Some(view.clone()),
            },
            &mut out,
        );
        let built = out.finish(false);

        let buttons = built
            .items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Button { .. }))
            .count();
        assert_eq!(buttons, 10, "{language}");
        for (at, item) in built.items.iter().enumerate() {
            assert!(
                item.rect.x >= 0.0 && item.rect.right() <= PANEL_WIDTH,
                "{:?}",
                item.rect
            );
            for other in &built.items[at + 1..] {
                let apart = item.rect.right() <= other.rect.x
                    || other.rect.right() <= item.rect.x
                    || item.rect.bottom() <= other.rect.y
                    || other.rect.bottom() <= item.rect.y;
                assert!(apart, "{:?} {:?}", item.rect, other.rect);
            }
            if let ItemKind::Button { text, .. } = &item.kind {
                let width = text.chars().count() as f64 * CHAR_WIDTH;
                assert!(width <= item.rect.width, "{language}: {text}");
            }
        }
    }
}

#[derive(Default)]
struct Exporter(Mutex<Vec<ExportRequest>>);

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.0).push(request.clone());
        Ok(Exported {
            path: PathBuf::from("Export").join("1.jpg"),
            width: 10,
            height: 10,
            bytes: 1,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

#[test]
fn an_export_is_asked_for_the_same_with_the_proof_on() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    let exporter = Arc::new(Exporter::default());
    rig.env.vm.set_exporter(exporter.clone());
    let (folder, _) = rig.env.images("album", &["1.jpg"]);
    rig.env.open(&folder);

    rig.env.vm.export_current();
    rig.env.settle();
    rig.run(ProofCommand::Toggle);
    assert!(rig.view().on);
    rig.env.vm.export_current();
    rig.env.settle();

    let requests = lock(&exporter.0).clone();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0], requests[1]);
}

struct NoTimer;

impl SlideTimer for NoTimer {
    fn start(&self, _time: Duration, _fire: Box<dyn FnOnce() + Send>) -> Box<dyn Send> {
        Box::new(())
    }
}

struct SlideStore;

impl SlideshowStore for SlideStore {
    fn load(&self) -> SlideshowSettings {
        SlideshowSettings::default()
    }

    fn save(&self, _value: &SlideshowSettings) -> io::Result<()> {
        Ok(())
    }
}

fn start_slideshow(env: &mut MainEnv) {
    env.vm.set_slideshow_timer(Arc::new(NoTimer));
    env.vm.set_slideshow_store(Arc::new(SlideStore));
    env.settle();
    env.vm.apply_feature("Feature.Slideshow.Start");
    env.settle();
    assert!(env.vm.feature_keys().contains(FeatureKey::SlideStop));
}

#[test]
fn a_running_slideshow_ends_before_the_profile_picker() {
    let mut rig = Rig::new(ColourSettings::default());
    let (folder, _) = rig.env.images("show", &["a.jpg", "b.jpg"]);
    rig.env.open(&folder);
    start_slideshow(&mut rig.env);

    rig.run(ProofCommand::Choose);

    assert!(!rig.env.vm.feature_keys().contains(FeatureKey::SlideStop));
}

struct NoWorkspace;

impl WorkspaceStore for NoWorkspace {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn basic_mode_drops_the_proof_and_its_badge_until_it_is_turned_off() {
    let mut rig = Rig::new(with_profile(MonitorManagement::Auto));
    rig.env
        .vm
        .set_workspace_store(Arc::new(NoWorkspace), WorkspaceSettings::default());
    rig.run(ProofCommand::Toggle);
    assert!(rig.env.vm.status_text().contains("Proof: Matte paper"));

    rig.env.vm.toggle_basic_mode();
    rig.env.settle();
    assert!(rig.env.vm.basic_mode());
    assert_eq!(rig.tables(), ColourTables::default());
    assert!(!rig.env.vm.status_text().contains("Matte paper"));

    rig.env.vm.toggle_basic_mode();
    rig.env.settle();
    assert_eq!(says(&rig.tables().proof), Some([1, 2, 1]));
    assert!(rig.env.vm.status_text().contains("Proof: Matte paper"));
}
