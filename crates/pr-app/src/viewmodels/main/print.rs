//! Rust-only, no C# counterpart: printing. Its state, events and hooks; `features` calls them.
//!
//! The form is modal; what it was opened for is checked again when it closes. The job takes the photos and the looks
//! the window holds for them when it starts, and runs on a worker (`coordinators::print`). Its one question comes
//! back as an event; the worker waits for the answer, and a cancel or a window close ends the wait.

use std::cell::RefCell;
use std::fmt;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc;

use pr_core::catalog::types::is_video_path;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;

use super::features::FeatureEvent;
use super::selection::pictures_only;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::print::{
    Decision, LayoutKind, Output, PhotoProblem, PrintAsk, PrintBackend, PrintForm, PrintJob, PrintReport,
    PrintSettings, PrintStop, PrintStore, Printer, QuestionForm, Target, run_print,
};
use crate::coordinators::reduced_picture::PhotoToPrint;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::print_texts as texts;
use crate::localization::video_texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

const OPEN_ID: &str = "Feature.File.Print.Open";
const CANCEL_ID: &str = "Feature.Print.Cancel";
const WORKER: &str = "print";
const SETTINGS_WORKER: &str = "print-settings";

struct Running {
    id: u64,
    cancel: CancelToken,
    /// Where the worker waits for the answer; taking it ends the wait.
    answer: RefCell<Option<mpsc::Sender<Option<Decision>>>>,
    /// Videos left out of the job.
    videos: usize,
}

#[derive(Default)]
pub(super) struct PrintState {
    backend: Option<PrintBackend>,
    store: Option<Arc<dyn PrintStore>>,
    /// `None` until read: there is no menu entry before.
    settings: Option<PrintSettings>,
    saving: bool,
    /// Changed while a write runs: written again after it.
    unsaved: bool,
    /// The printer chosen in this session.
    printer: Option<Printer>,
    running: Option<Running>,
    next_id: u64,
}

impl fmt::Debug for PrintState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrintState")
            .field("connected", &self.backend.is_some())
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PrintEvent {
    Loaded(PrintSettings),
    Saved(Result<(), String>),
    Page {
        id: u64,
        page: usize,
        total: usize,
    },
    Question {
        id: u64,
        problems: Vec<PhotoProblem>,
    },
    Done {
        id: u64,
        result: Result<PrintReport, PrintStop>,
    },
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

fn menu_item(id: &str, text: String) -> MenuItemModel {
    MenuItemModel {
        id: id.to_owned(),
        kind: MenuItemKind::Command,
        automation_name: Some(text.clone()),
        text,
        shortcut_text: None,
        is_enabled: true,
        is_checked: false,
        children: Vec::new(),
    }
}

impl MainViewModel {
    /// Gives printing its parts and `output-settings.json`, read on a worker; the menu entry shows once it is read.
    pub fn set_print_backend(&mut self, backend: PrintBackend, store: Arc<dyn PrintStore>) {
        self.features.print.backend = Some(backend);
        self.features.print.store = Some(Arc::clone(&store));
        let inbox = self.inbox.clone();
        self.runner.run(
            SETTINGS_WORKER,
            Box::new(move || {
                let settings = catch_job(|| store.load(), |_| PrintSettings::default());
                let event = PrintEvent::Loaded(settings);
                inbox.send(MainEvent::Feature(FeatureEvent::Print(event)));
            }),
        );
    }

    /// The parts of printing, which a photo book is made with too.
    pub(super) fn print_backend(&self) -> Option<PrintBackend> {
        self.features.print.backend.clone()
    }

    pub(super) fn print_idle(&self) -> bool {
        let state = &self.features.print;
        let loading = state.store.is_some() && state.settings.is_none();
        state.running.is_none() && !state.saving && !loading
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn print_heavy(&self) -> bool {
        self.features.print.running.is_some()
    }

    /// Cancels the heavy job because the window closes; `print_heavy` stays true until it has cleaned up.
    pub(super) fn print_stop_job(&self) {
        if let Some(running) = &self.features.print.running {
            running.cancel.cancel();
            running.answer.borrow_mut().take();
        }
    }

    pub(super) fn print_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.print;
        if state.backend.is_none() || state.settings.is_none() {
            return Vec::new();
        }
        if state.running.is_some() {
            vec![menu_item(CANCEL_ID, texts::menu_cancel(&self.language()))]
        } else if self.has_images() {
            vec![menu_item(OPEN_ID, texts::menu_print(&self.language()))]
        } else {
            Vec::new()
        }
    }

    pub(super) fn print_action(&mut self, id: &str) -> ChangeSet {
        match id {
            OPEN_ID => self.print_with_options(),
            CANCEL_ID => {
                self.print_cancel();
                repaint()
            }
            _ => ChangeSet::default(),
        }
    }

    /// Shows the print form for what Print takes now and does what it says.
    fn print_with_options(&mut self) -> ChangeSet {
        let (mut changes, mut next) = self.begin_print();
        if next.is_some() {
            // A slideshow ends before the dialog covers it.
            changes.merge(self.slideshow_interrupt());
        }
        while let Some(ask) = next {
            let values = self.dialog_service.show_form(&ask.title(), ask.form());
            let (more, again) = self.finish_print(ask, values);
            changes.merge(more);
            next = again;
        }
        changes
    }

    /// The first half of "Print...": what the form is for, or `None` and what was told.
    pub fn begin_print(&mut self) -> (ChangeSet, Option<PrintAsk>) {
        let state = &self.features.print;
        let Some(settings) = state.settings.clone().filter(|_| state.backend.is_some()) else {
            return (ChangeSet::default(), None);
        };
        // No dialog over a window that is closing.
        if self.is_closed || self.close_deferred.get() {
            return (ChangeSet::default(), None);
        }
        if self.batch_running() || self.other_heavy_job() {
            return (self.show_operation_busy(), None);
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return (self.show_action_not_run(), None);
        }
        let selected = self.selected_photos();
        let current = self.export_source();
        if selected.is_empty() && current.is_none() {
            return (ChangeSet::default(), None);
        }
        let (pictures, videos) = pictures_only(selected.clone());
        if pictures.is_empty() && videos > 0 {
            return (self.show_videos_skipped(videos), None);
        }
        if selected.is_empty() && current.as_deref().is_some_and(is_video_path) {
            return (self.refuse_video(), None);
        }
        let shown = self.catalog.paths();
        let folder = current
            .as_deref()
            .or_else(|| selected.first().map(String::as_str))
            .and_then(|photo| Path::new(photo).parent())
            .map(|folder| folder.to_string_lossy().into_owned())
            .unwrap_or_default();
        let form = PrintForm {
            language: self.language(),
            settings,
            printer: self.features.print.printer.clone(),
            photos: pictures.len().max(1),
            sheet_photos: if selected.is_empty() {
                pictures_only(shown.to_vec()).0.len()
            } else {
                pictures.len()
            },
            folder,
        };
        let ask = PrintAsk {
            logic: Rc::new(form),
            selected,
            current,
            shown,
            folder_epoch: self.folder_load_epoch,
        };
        (ChangeSet::default(), Some(ask))
    }

    /// The form closed with `values` (`None`: cancelled). It ran a nested message loop, so everything is checked
    /// again. An answer that is `Some` asks for the form once more, now with the chosen printer.
    pub fn finish_print(
        &mut self,
        ask: PrintAsk,
        values: Option<pr_core::abstractions::FormValues>,
    ) -> (ChangeSet, Option<PrintAsk>) {
        let Some(values) = values else {
            return (ChangeSet::default(), None);
        };
        if let Some(refused) = self.print_refused(&ask) {
            return (refused, None);
        }
        let Some(backend) = self.features.print.backend.clone() else {
            return (ChangeSet::default(), None);
        };
        let settings = ask.logic.read(&values);
        self.remember_print_settings(settings.clone());
        if ask.logic.wants_printer(&values) {
            return match backend.printers.choose() {
                Ok(Some(printer)) => {
                    self.features.print.printer = Some(printer.clone());
                    let mut form = PrintForm::clone(&ask.logic);
                    form.printer = Some(printer);
                    form.settings = settings;
                    let next = PrintAsk {
                        logic: Rc::new(form),
                        ..ask
                    };
                    (ChangeSet::default(), Some(next))
                }
                Ok(None) => (ChangeSet::default(), None),
                Err(detail) => (self.show_print_failure(&detail), None),
            };
        }
        let output = match settings.target {
            Target::Printer => match self.features.print.printer.clone() {
                Some(printer) => Output::Printer(printer),
                None => return (ChangeSet::default(), None),
            },
            Target::Pdf => match PrintForm::name(&values) {
                Some(stem) if !settings.folder.is_empty() => Output::Pdf {
                    folder: settings.folder.clone().into(),
                    stem,
                },
                _ => return (ChangeSet::default(), None),
            },
        };
        let paths = if !ask.selected.is_empty() {
            ask.selected.clone()
        } else if settings.layout == LayoutKind::Contact {
            let code = self.language();
            let question = texts::confirm_all(&code, pictures_only(ask.shown.to_vec()).0.len());
            if !self.dialog_service.show_confirmation(&texts::title(&code), &question) {
                return (ChangeSet::default(), None);
            }
            // The question ran a nested message loop too.
            if let Some(refused) = self.print_refused(&ask) {
                return (refused, None);
            }
            ask.shown.to_vec()
        } else {
            ask.current.clone().into_iter().collect()
        };
        (self.start_print(backend, settings, output, paths), None)
    }

    /// Why the job of `ask` cannot start any more.
    fn print_refused(&mut self, ask: &PrintAsk) -> Option<ChangeSet> {
        if self.is_closed || self.close_deferred.get() {
            Some(ChangeSet::default())
        } else if ask.folder_epoch != self.folder_load_epoch || !self.deferred.is_empty() {
            Some(self.show_action_not_run())
        } else if self.batch_running() || self.other_heavy_job() {
            Some(self.show_operation_busy())
        } else {
            None
        }
    }

    fn start_print(
        &mut self,
        backend: PrintBackend,
        settings: PrintSettings,
        output: Output,
        paths: Vec<String>,
    ) -> ChangeSet {
        let (paths, videos) = pictures_only(paths);
        if paths.is_empty() {
            return ChangeSet::default();
        }
        let total = paths.len().div_ceil(settings.per_page());
        let photos = paths
            .into_iter()
            .map(|path| PhotoToPrint {
                held: self.held_look(&path),
                path,
            })
            .collect();
        let job = PrintJob {
            photos,
            settings,
            output,
        };
        // The job decodes the sensor data itself.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let state = &mut self.features.print;
        state.next_id = state.next_id.wrapping_add(1);
        let id = state.next_id;
        let cancel = CancelToken::new();
        let (answer, answers) = mpsc::channel();
        state.running = Some(Running {
            id,
            cancel: cancel.clone(),
            answer: RefCell::new(Some(answer)),
            videos,
        });
        let inbox = self.inbox.clone();
        let window_thread = std::thread::current().id();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let send = |event| inbox.send(MainEvent::Feature(FeatureEvent::Print(event)));
                let result = catch_job(
                    || {
                        run_print(
                            &job,
                            &backend,
                            &cancel,
                            &|page, total| send(PrintEvent::Page { id, page, total }),
                            &mut |problems| {
                                // A job run on the window's own thread (no worker could start) cannot be answered.
                                if std::thread::current().id() == window_thread {
                                    return None;
                                }
                                send(PrintEvent::Question { id, problems });
                                answers.recv().ok().flatten()
                            },
                        )
                    },
                    |text| Err(PrintStop::Failed(text)),
                );
                send(PrintEvent::Done { id, result });
            }),
        );
        let code = self.language();
        let mut changes = self.set_status_text(&texts::progress(&code, 1, total));
        changes.merge(repaint());
        changes
    }

    fn remember_print_settings(&mut self, settings: PrintSettings) {
        if self.features.print.settings.as_ref() != Some(&settings) {
            self.features.print.settings = Some(settings);
            self.save_print_settings();
        }
    }

    /// One write at a time.
    fn save_print_settings(&mut self) {
        let state = &mut self.features.print;
        if state.saving {
            state.unsaved = true;
            return;
        }
        let (Some(store), Some(settings)) = (state.store.clone(), state.settings.clone()) else {
            return;
        };
        state.saving = true;
        state.unsaved = false;
        let inbox = self.inbox.clone();
        self.runner.run(
            SETTINGS_WORKER,
            Box::new(move || {
                let result = catch_job(|| store.save(&settings).map_err(|error| error.kind().to_string()), Err);
                let event = PrintEvent::Saved(result);
                inbox.send(MainEvent::Feature(FeatureEvent::Print(event)));
            }),
        );
    }

    fn show_print_failure(&mut self, detail: &str) -> ChangeSet {
        // The detail may name files: it is shown, not logged.
        self.log.error("Printing failed", None);
        let text = texts::failed(&self.language(), detail);
        self.set_failure_status(&text)
    }

    pub(super) fn print_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn print_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn print_event(&mut self, event: PrintEvent) -> ChangeSet {
        match event {
            PrintEvent::Loaded(settings) => {
                self.features.print.settings = Some(settings);
                repaint()
            }
            PrintEvent::Saved(result) => {
                self.features.print.saving = false;
                if let Err(detail) = result {
                    self.log
                        .error(&format!("Could not save the print settings: {detail}"), None);
                }
                if self.features.print.unsaved {
                    self.save_print_settings();
                }
                ChangeSet::default()
            }
            PrintEvent::Page { id, page, total } => {
                let running = self.features.print.running.as_ref();
                if !running.is_some_and(|running| running.id == id && !running.cancel.is_canceled()) {
                    return ChangeSet::default();
                }
                let text = texts::progress(&self.language(), page, total);
                self.set_status_text(&text)
            }
            PrintEvent::Question { id, problems } => self.ask_about_print(id, problems),
            PrintEvent::Done { id, result } => self.finish_print_job(id, result),
        }
    }

    fn ask_about_print(&mut self, id: u64, problems: Vec<PhotoProblem>) -> ChangeSet {
        let running = self.features.print.running.as_ref();
        if !running.is_some_and(|running| running.id == id && !running.cancel.is_canceled()) {
            return ChangeSet::default();
        }
        let code = self.language();
        let changes = self.slideshow_interrupt();
        let form = QuestionForm {
            language: code.clone(),
            problems,
        };
        let answer = self
            .dialog_service
            .show_form(&texts::question_title(&code), Rc::new(form))
            .map(|values| QuestionForm::decision(&values));
        // The window may have closed or Esc stopped the job while the question was open.
        if let Some(running) = self.features.print.running.as_ref().filter(|running| running.id == id) {
            if answer.is_none() {
                running.cancel.cancel();
            }
            if let Some(sender) = running.answer.borrow().as_ref() {
                // A worker that is gone takes no answer.
                let _ = sender.send(answer);
            }
        }
        changes
    }

    fn finish_print_job(&mut self, id: u64, result: Result<PrintReport, PrintStop>) -> ChangeSet {
        let Some(running) = self.features.print.running.take_if(|running| running.id == id) else {
            return ChangeSet::default();
        };
        let code = self.language();
        let mut changes = match result {
            Ok(report) if report.pages == 0 => self.set_failure_status(&texts::nothing_printed(&code)),
            Ok(report) => {
                let mut text = match &report.file {
                    Some(file) => {
                        let file = file.to_string_lossy();
                        texts::saved(&code, get_file_name(&file), report.left_out)
                    }
                    None => texts::printed(&code, report.pages, report.left_out),
                };
                if running.videos > 0 {
                    text.push(' ');
                    text.push_str(&video_texts::videos_skipped(&code, running.videos));
                }
                self.set_status_text(&text)
            }
            Err(PrintStop::Cancelled) => self.set_status_text(&texts::cancelled(&code)),
            Err(PrintStop::Failed(detail)) => self.show_print_failure(&detail),
        };
        changes.merge(repaint());
        changes
    }

    pub(super) fn print_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    /// The job keeps the paths it captured: a photo that is gone by then is a failure of that photo.
    pub(super) fn print_source_left(&mut self) {}

    pub(super) fn print_close(&mut self) {
        self.print_stop_job();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn print_cancel(&mut self) -> bool {
        let running = self.features.print.running.as_ref();
        if running.is_none_or(|running| running.cancel.is_canceled()) {
            return false;
        }
        self.print_stop_job();
        true
    }
}
