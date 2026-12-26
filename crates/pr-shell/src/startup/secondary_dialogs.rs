//! The PRODUCTION `SecondaryWindowDialogs`. C# source: the dialog-building bodies of `Win32SecondaryWindowPort` (baseline `d92d6aae`, `Dialogs/Native/Win32SecondaryWindowPort.cs`) and the `BenchmarkDialogSeams` record (21-27); the external editor windows are the bodies of the same file at baseline `6b14662f`.
//! The routing, the open list, the nested modal run and `dispose` are `pr_platform_win::dialogs::secondary_window_port`; this type only builds each dialog from the services and says how to read its result.
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use pr_app::coordinators::zoom_detail::BackgroundRunner;
use pr_app::presenters::benchmark::{BenchmarkFileScan, BenchmarkSessionFactory, BenchmarkSummarySave};
use pr_app::presenters::recovery_presentation::RecoveryTimeFormatter;
use pr_app::presenters::recovery_window::RecoveryWindowOptions;
use pr_app::presenters::secondary::DiagnosticsPresenter;
use pr_app::presenters::secondary::NumberFormatting;
use pr_app::presenters::settings::load::SettingsPresenterOptions;
use pr_app::presenters::settings::load::SharedLocalization;
use pr_app::services::contracts::ClipboardService;
use pr_core::abstractions::{BatchReviewItem, FileSystem, Log, SettingsTarget, ShellIntegration, SkippedEntry};
use pr_core::catalog::types::LatestExplorerSnapshot;
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::recovery_check::RecoveryFileCheck;
use pr_core::file_actions::recovery_retry::RecoveryRetryService;
use pr_core::settings::app_settings::SettingsTexts;
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::settings::store::SettingsStore;
use pr_core::updates::checker::UpdateCheck;
use pr_imaging::decoder_traits::ImageDecoderFactory;
use pr_l10n::localizer::Localizer;
use pr_l10n::tr;
use pr_platform_win::dialogs::action_profiles::{DialogWarningSink, FileFilterText, TaskDialogWarningSink};
use pr_platform_win::dialogs::benchmark::state::{OpenInExplorerFn, PickFolderFn};
use pr_platform_win::dialogs::file_dialog::ShellFileDialog;
use pr_platform_win::dialogs::folder_dialog::FolderPicker;
use pr_platform_win::dialogs::folder_dialog::ShellFolderDialog;
use pr_platform_win::dialogs::native::chrome::NativeDialogChrome;
use pr_platform_win::dialogs::native::external_editor_product_name;
use pr_platform_win::dialogs::native::external_editors_dialog::{ExternalEditorsDialog, ExternalEditorsEdit};
use pr_platform_win::dialogs::native::text_prompt_dialog::{TextPromptContent, TextPromptDialog};
use pr_platform_win::dialogs::secondary_window_port::try_read_recovery_entries;
use pr_platform_win::dialogs::secondary_window_port::{
    ActionProfilesOpener, ExternalEditorsOpener, PreparedDialog, SecondaryWindowDialogs,
};
use pr_platform_win::dialogs::task_dialog::TaskDialogPort;
use pr_platform_win::dialogs::{
    action_profiles::ActionProfilesDialog,
    benchmark::state::{BenchmarkDialog, BenchmarkOptions},
    diagnostics::DiagnosticsDialog,
    native::{
        dialog::{ID_OK, NativeDialog},
        list_dialog::{ListDialog, ListDialogContent},
    },
    recovery::{RecoveryDialog, RecoveryDialogSeams, RecoveryDialogServices, RecoveryTextSource},
    settings::dialog::frame::{SettingsDialog, SettingsDialogArgs, SettingsDialogOptions, ShowExternalEditorsFn},
    zoom_prompt::ZoomPromptDialog,
};
use pr_platform_win::win32::structs::Hwnd;

/// The services the C# port asked its `IServiceProvider` for with `GetService<T>()` (an absent one is `None`, exactly the C# `null` return) and
/// `GetRequiredService<T>()` (fields that are not `Option`). Built from the shared graph and handed to
/// [`ProductionSecondaryWindowDialogs::new`]; the settings of the current UI language are read through `localization` at use time.
pub struct DialogServices {
    /// `GetService<SettingsStore>()`: `None` = Settings opens nothing (`settings` answers `None`).
    pub settings_store: Option<Arc<SettingsStore>>,
    /// `GetService<LocalizationService>()`.
    pub localization: Option<SharedLocalization>,
    /// `GetService<IUpdateChecker>()`.
    pub update_checker: Option<Arc<dyn UpdateCheck>>,
    /// `GetService<IImageDecoderFactory>()`.
    pub decoder_factory: Option<Arc<dyn ImageDecoderFactory>>,
    /// `GetService<OperationJournal>()`: `None` = Recovery opens nothing.
    pub journal: Option<Arc<OperationJournal>>,
    /// `GetService<RecoveryRetryService>()`: `None` = the Retry button is never enabled.
    pub recovery_retry: Option<Arc<RecoveryRetryService>>,
    /// `GetService<IFileSystem>()` (always registered in production; the checker of the Recovery window is `RecoveryFileCheck::new(file_system)`).
    pub file_system: Arc<dyn FileSystem>,
    /// `GetService<ReviewMetrics>()`.
    pub metrics: Option<Arc<ReviewMetrics>>,
    /// `GetService<LatestExplorerSnapshot>()`.
    pub explorer_snapshot: Option<Arc<LatestExplorerSnapshot>>,
    /// The texts of `pr_core::settings` (`SettingsPresenterOptions::settings_texts`).
    pub settings_texts: Arc<dyn SettingsTexts>,
    /// `WindowsShellIntegration` (`SettingsPresenterOptions::shell_integration`).
    pub shell_integration: Arc<dyn ShellIntegration>,
    /// `RamBudgetPolicy.GetPhysicalMemoryBytes()` (`SettingsPresenterOptions::physical_memory_bytes`).
    pub physical_memory_bytes: i64,
    /// Runs the Recovery check/retry jobs and the Benchmark scan/profile/save jobs off the UI thread (`ThreadRunner` in production).
    pub runner: Arc<dyn BackgroundRunner>,
    /// `BenchmarkProfileSession.Factory(PixelBufferImageCodec.Instance, () => new WicDirectDecoder(..))`.
    pub benchmark_sessions: BenchmarkSessionFactory,
}

impl std::fmt::Debug for DialogServices {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialogServices").finish_non_exhaustive()
    }
}

/// What the host (the composition root) gives the factory besides the graph services.
pub struct DialogHostParts {
    /// `GetService<IClipboardService>()`: the Copy buttons of Recovery and Diagnostics.
    pub clipboard: Rc<dyn ClipboardService>,
    /// `GetService<IShellFileDialog>()`: Import/Export, the exe picker, Action profiles files.
    pub file_dialog: Rc<dyn ShellFileDialog>,
    /// `GetService<IShellFolderDialog>()`: the Benchmark folder button (through `FolderPicker.UsableInitialFolder`).
    pub folder_dialog: Rc<dyn ShellFolderDialog>,
    /// Logs `"Folder dialog failed"` style errors and the RV-A14 journal read error.
    pub log: Arc<dyn Log>,
    /// The version text of Settings (`SettingsDialogOptions::version`).
    pub version: Option<String>,
    /// The catalog of the CURRENT language, evaluated per dialog (C# `Tr`): `Localizer::current` in production, a fixed catalog in tests.
    pub localizer: Box<dyn Fn() -> Arc<Localizer>>,
    /// The user-locale number formatting (`DiagnosticsPresenter.Build`, `ListDialogContent::for_batch_review`): `WindowsNumberFormatting` in production.
    pub numbers: Rc<dyn NumberFormatting>,
    /// The local time text of the Recovery window (`RecoveryTextSource`): `WindowsRecoveryTimeFormatter` in production.
    pub time: Rc<dyn RecoveryTimeFormatter>,
    /// The digit-group separator of the .NET `N0` format (`RecoveryTextSource`): `locale::group_separator()` in production.
    pub group_separator: String,
    /// C# `DateTime.Now.ToString("T")` for the "done" line of the Recovery window (`RecoveryWindowOptions::current_time_text`): `locale::local_long_time_text` in production.
    pub current_time_text: Arc<dyn Fn() -> String + Send + Sync>,
}

impl std::fmt::Debug for DialogHostParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialogHostParts").finish_non_exhaustive()
    }
}

/// C# `BenchmarkDialogSeams` (record, 21-27): the replaceable parts of the Benchmark window; `None` = the real one.
#[derive(Default, Clone)]
pub struct BenchmarkDialogSeams {
    /// C# `Sessions`.
    pub sessions: Option<BenchmarkSessionFactory>,
    /// C# `Scan`.
    pub scan: Option<BenchmarkFileScan>,
    /// C# `Save`.
    pub save: Option<BenchmarkSummarySave>,
    /// C# `PickFolder`.
    pub pick_folder: Option<PickFolderFn>,
    /// C# `OpenInExplorer`.
    pub open_in_explorer: Option<OpenInExplorerFn>,
}

impl std::fmt::Debug for BenchmarkDialogSeams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BenchmarkDialogSeams").finish_non_exhaustive()
    }
}

/// The other constructor arguments of the C# port that belong to the dialogs (`chrome`, `warnings`, `benchmark`, `recovery`). `Default` = the real ones.
#[derive(Default)]
pub struct DialogFactorySeams {
    /// C# `chrome`: `None` = `default_chrome()` of the native base.
    pub chrome: Option<Rc<dyn NativeDialogChrome>>,
    /// C# `warnings`: `None` = `TaskDialogWarningSink::instance()`.
    pub warnings: Option<Rc<dyn DialogWarningSink>>,
    /// C# `benchmark`.
    pub benchmark: BenchmarkDialogSeams,
    /// C# `RecoveryDialogSeams.Messages`.
    pub recovery_messages: Option<Rc<dyn TaskDialogPort>>,
    /// C# `RecoveryDialogSeams.Explorer`.
    pub recovery_explorer: Option<pr_platform_win::dialogs::recovery::ExplorerSeam>,
    /// C# `RecoveryDialogSeams.AutoCheck` negated: `true` = do not start the live check (tests drive each step).
    pub recovery_no_auto_check: bool,
}

impl std::fmt::Debug for DialogFactorySeams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialogFactorySeams").finish_non_exhaustive()
    }
}

/// The production implementation of `SecondaryWindowDialogs`. UI thread only (`Rc`).
pub struct ProductionSecondaryWindowDialogs {
    services: Rc<DialogServices>,
    host: DialogHostParts,
    seams: DialogFactorySeams,
}

impl std::fmt::Debug for ProductionSecondaryWindowDialogs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProductionSecondaryWindowDialogs")
            .finish_non_exhaustive()
    }
}

impl ProductionSecondaryWindowDialogs {
    /// The graph services, the host parts and the seams.
    pub fn new(services: Rc<DialogServices>, host: DialogHostParts, seams: DialogFactorySeams) -> Self {
        Self { services, host, seams }
    }
}

impl ProductionSecondaryWindowDialogs {
    /// C# `ShowSettings` 97-115: an absent store returns None; constructs the `SettingsDialogArgs` from the shared services; `finish(_)` = `dialog.saved()`.
    fn prepare_settings(
        &self,
        target: SettingsTarget,
        show_action_profiles: ActionProfilesOpener,
        show_external_editors: Option<ExternalEditorsOpener>,
    ) -> Option<PreparedDialog<bool>> {
        let store = self.services.settings_store.as_ref()?;
        let mut presenter = SettingsPresenterOptions::new(
            self.services.physical_memory_bytes,
            self.services.settings_texts.clone(),
            self.services.shell_integration.clone(),
        );
        presenter.store = Some(store.clone());
        presenter.localization = self.services.localization.clone();
        presenter.update_checker = self.services.update_checker.clone();
        let editors = show_external_editors.map(|open| -> ShowExternalEditorsFn {
            Rc::new(move |owner, list, default| Ok(open(owner, list, default)))
        });
        let args = SettingsDialogArgs {
            current: (*store.current()).clone(),
            presenter,
            decoder_factory: self.services.decoder_factory.clone(),
            options: SettingsDialogOptions {
                files: Some(self.host.file_dialog.clone()),
                warnings: self.seams.warnings.clone(),
                target,
                version: self.host.version.clone(),
                show_action_profiles: Some(Rc::new(move |owner, actions| Ok(show_action_profiles(owner, actions)))),
                show_external_editors: editors,
                // Rust-only: the Appearance combo on the General page, applied live.
                appearance: Some(Rc::new(
                    pr_platform_win::dialogs::settings::pages::general_appearance::LiveAppearance::new(),
                )),
                ..Default::default()
            },
            chrome: self.seams.chrome.clone(),
        };
        match SettingsDialog::new(args) {
            Ok(dialog) => {
                let native = dialog.native().clone();
                Some(PreparedDialog::new(native, Box::new(move |_| dialog.saved())))
            }
            Err(error) => {
                // Forced : the user pressed the gear and sees nothing, so the trace must exist even while logging is off
                // (C#: the exception of `new SettingsDialog(..)` reached the dispatcher handler, which logs forced).
                pr_app::misc::app_log::AppLog::global().error_forced("Settings dialog could not be created", &error);
                None
            }
        }
    }
}

impl SecondaryWindowDialogs for ProductionSecondaryWindowDialogs {
    /// `prepare_settings` without the external editors manager.
    fn settings(
        &self,
        target: SettingsTarget,
        show_action_profiles: ActionProfilesOpener,
    ) -> Option<PreparedDialog<bool>> {
        self.prepare_settings(target, show_action_profiles, None)
    }

    /// C# `ShowSettings` with `ShowExternalEditors`: "Manage editors..." opens the manager through the port.
    fn settings_with_editors(
        &self,
        target: SettingsTarget,
        show_action_profiles: ActionProfilesOpener,
        show_external_editors: ExternalEditorsOpener,
    ) -> Option<PreparedDialog<bool>> {
        self.prepare_settings(target, show_action_profiles, Some(show_external_editors))
    }

    /// C# `ShowExternalEditors`: `new ExternalEditorsDialog(editors, defaultId, files, warnings, ExternalEditorProductName.Suggest, chrome)`.
    fn external_editors(
        &self,
        editors: &[ExternalEditor],
        default_id: Option<&str>,
    ) -> Option<PreparedDialog<Option<ExternalEditorsEdit>>> {
        let dialog = ExternalEditorsDialog::new(
            editors,
            default_id,
            Some(self.host.file_dialog.clone()),
            self.seams.warnings.clone(),
            Some(Rc::new(external_editor_product_name::suggest)),
            self.seams.chrome.clone(),
        );
        let native = dialog.native().clone();
        Some(PreparedDialog::new(
            native,
            Box::new(move |id| (id == ID_OK).then(|| dialog.outcome())),
        ))
    }

    /// The picker half of C# `PromptAddExternalEditor`. A picker failure is logged and shown like the Browse button of the manager (the C# exception reached
    /// the guard of the menu command; this seam cannot pass it on).
    fn pick_executable(&self, owner: Hwnd, initial_folder: Option<&str>) -> Option<String> {
        match self.host.file_dialog.pick_open_file(
            owner,
            &tr::dialog_external_editor_add_title(),
            &FileFilterText::parse(&tr::dialog_file_filter_executable()),
            initial_folder,
        ) {
            Ok(path) => path.filter(|path| !path.trim().is_empty()),
            Err(error) => {
                self.host
                    .log
                    .error(&format!("File dialog failed (0x{:08X})", error.0 as u32), None);
                // Production gives no warning sink (`None` = the real task dialog).
                self.seams
                    .warnings
                    .clone()
                    .unwrap_or_else(TaskDialogWarningSink::instance)
                    .show_warning(owner, &tr::dialog_settings_open_failed_title(), &error.message());
                None
            }
        }
    }

    /// The name half of C# `PromptAddExternalEditor`: `new TextPromptDialog(title, label, initial, chrome)`.
    fn text_prompt(&self, title: &str, label: &str, initial: &str) -> Option<PreparedDialog<Option<String>>> {
        let dialog = TextPromptDialog::new(title, label, initial, self.seams.chrome.clone());
        Some(prepared_text_prompt(dialog))
    }

    /// Rust-only: the same box, but Apply takes a blank text.
    fn text_prompt_allow_empty(
        &self,
        title: &str,
        label: &str,
        initial: &str,
    ) -> Option<PreparedDialog<Option<String>>> {
        let content = TextPromptContent::new(title, label, initial).allowing_empty();
        let dialog = TextPromptDialog::with_content(content, self.seams.chrome.clone());
        Some(prepared_text_prompt(dialog))
    }

    /// C# `PromptDefaultExternalEditor`: `new ListDialog(content, chrome)`; OK answers the selected row (the port checks it against the list).
    fn choice_list(&self, content: ListDialogContent) -> Option<PreparedDialog<Option<usize>>> {
        let list = Rc::new(ListDialog::new(content));
        let dialog = NativeDialog::with_chrome(list.clone(), self.seams.chrome.clone());
        Some(PreparedDialog::new(
            dialog,
            Box::new(move |id| {
                (id == ID_OK)
                    .then(|| usize::try_from(list.selected_index()).ok())
                    .flatten()
            }),
        ))
    }

    /// C# `ShowRecovery` 131-158 up to the
    /// C# recovery builder.
    fn recovery(&self, owner: Hwnd) -> Option<PreparedDialog<()>> {
        let journal = self.services.journal.clone()?;
        let entries = try_read_recovery_entries(
            || journal.read_pending_and_failed_operations(),
            &*self.host.log,
            // C# `_warnings ?? TaskDialogWarningSink.Instance`: production gives no sink and the user is still told.
            &|title, message| {
                self.seams
                    .warnings
                    .clone()
                    .unwrap_or_else(TaskDialogWarningSink::instance)
                    .show_warning(owner, title, message);
            },
        )?;
        let options = recovery_window_options(&self.services, &journal, self.host.current_time_text.clone());
        let services = RecoveryDialogServices {
            texts: RecoveryTextSource::new(
                (self.host.localizer)(),
                self.host.time.clone(),
                self.host.group_separator.clone(),
            ),
            runner: self.services.runner.clone(),
        };
        let clipboard = self.host.clipboard.clone();
        let seams = RecoveryDialogSeams {
            messages: self.seams.recovery_messages.clone(),
            copy: Some(Rc::new(move |text| clipboard.try_set_text(text))),
            explorer: self.seams.recovery_explorer.clone(),
            auto_check: !self.seams.recovery_no_auto_check,
        };
        let dialog = RecoveryDialog::new(entries, options, services, seams, self.seams.chrome.clone());
        Some(PreparedDialog::new(
            dialog.native().clone(),
            Box::new(move |_| drop(dialog)),
        ))
    }

    /// C# `ShowBenchmark` 195-208 up to the
    /// C# benchmark builder; returns its native dialog without showing it.
    fn benchmark(&self, folder: Option<&Path>) -> Option<pr_platform_win::dialogs::native::dialog::NativeDialog> {
        let folder_dialog = self.host.folder_dialog.clone();
        let log = self.host.log.clone();
        let default_pick: PickFolderFn = Rc::new(move |owner, title, initial| {
            match folder_dialog.show(owner, title, FolderPicker::usable_initial_folder(initial).as_deref()) {
                Ok(path) => path,
                Err(error) => {
                    log.error(&format!("Folder dialog failed (0x{:08X})", error.0 as u32), None);
                    None
                }
            }
        });
        let options = BenchmarkOptions {
            pick_folder: Some(self.seams.benchmark.pick_folder.clone().unwrap_or(default_pick)),
            open_in_explorer: self.seams.benchmark.open_in_explorer.clone(),
            scan: self.seams.benchmark.scan.clone(),
            save: self.seams.benchmark.save.clone(),
            chrome: self.seams.chrome.clone(),
            runner: Some(self.services.runner.clone()),
            pictures_folder: None,
        };
        let factory = self
            .seams
            .benchmark
            .sessions
            .clone()
            .unwrap_or_else(|| self.services.benchmark_sessions.clone());
        let folder = folder.map(|path| path.to_string_lossy().into_owned());
        let dialog = BenchmarkDialog::new(folder.as_deref(), factory, options);
        Some(dialog.native().clone())
    }

    /// C# `ShowActionProfiles` 237.
    fn action_profiles(&self, actions: &[ReviewAction]) -> Option<PreparedDialog<Option<Vec<ReviewAction>>>> {
        let dialog = ActionProfilesDialog::new(
            actions,
            Some(self.host.file_dialog.clone()),
            self.seams.warnings.clone(),
            self.seams.chrome.clone(),
        );
        let native = dialog.native().clone();
        Some(PreparedDialog::new(
            native,
            Box::new(move |id| (id == ID_OK).then(|| dialog.actions())),
        ))
    }

    /// C# `ShowDiagnostics` 241-252.
    fn diagnostics(&self) -> Option<PreparedDialog<()>> {
        let snapshot = self
            .services
            .metrics
            .as_ref()
            .map(|metrics| metrics.snapshot())
            .unwrap_or_else(|| ReviewMetrics::new().snapshot());
        let explorer = self
            .services
            .explorer_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.current());
        let display = DiagnosticsPresenter::build(
            &snapshot,
            explorer.as_deref(),
            &(self.host.localizer)(),
            &*self.host.numbers,
        );
        let clipboard = self.host.clipboard.clone();
        let dialog = DiagnosticsDialog::new(
            display,
            Some(Box::new(move |text| clipboard.try_set_text(text))),
            self.seams.chrome.clone(),
        );
        Some(PreparedDialog::new(dialog.native().clone(), Box::new(|_| ())))
    }

    /// C# `ShowSkippedFiles` 254-258.
    fn skipped_files(&self, entries: &[SkippedEntry]) -> Option<PreparedDialog<()>> {
        let localizer = (self.host.localizer)();
        let dialog = NativeDialog::with_chrome(
            Rc::new(ListDialog::new(ListDialogContent::for_skipped_files(
                entries, &localizer,
            ))),
            self.seams.chrome.clone(),
        );
        Some(PreparedDialog::new(dialog, Box::new(|_| ())))
    }

    /// C# `ShowBatchReview` 260-264.
    fn batch_review(&self, items: &[BatchReviewItem]) -> Option<PreparedDialog<bool>> {
        let localizer = (self.host.localizer)();
        let content = ListDialogContent::for_batch_review(items, &localizer, &*self.host.numbers);
        let dialog = NativeDialog::with_chrome(Rc::new(ListDialog::new(content)), self.seams.chrome.clone());
        Some(PreparedDialog::new(dialog, Box::new(|id| id == ID_OK)))
    }

    /// C# `PromptCustomZoom` 266-270.
    fn custom_zoom(&self, current_percent: i32) -> Option<PreparedDialog<Option<i32>>> {
        let dialog = ZoomPromptDialog::new(current_percent, self.seams.chrome.clone());
        let native = dialog.native().clone();
        Some(PreparedDialog::new(
            native,
            Box::new(move |id| if id == ID_OK { dialog.value() } else { None }),
        ))
    }
}

/// C# `Win32SecondaryWindowPort.ShowRecovery` 148-160, the delegates handed to `new RecoveryDialog(...)`: Retry is
/// `RetryMoveOrCopyAsync(entry, confirmedFinishCancelled: true)` (the window confirms a user-cancelled entry explicitly first), Clear is
/// `journal.Dismiss`, the checker reads through `RecoveryFileCheck`, and the permanent-delete warning of the Retry question reads
/// `SettingsStore.Current.AllowPermanentDeleteWithoutRecycleBin` at the moment it is asked (`false` without a settings store).
pub fn recovery_window_options(
    services: &DialogServices,
    journal: &Arc<OperationJournal>,
    current_time_text: Arc<dyn Fn() -> String + Send + Sync>,
) -> RecoveryWindowOptions {
    let retry = services.recovery_retry.clone().map(|service| {
        Arc::new(move |entry: &JournalEntry| {
            service
                .retry_move_or_copy(entry, true, &pr_core::sync::CancelToken::new())
                .map_err(|_| "canceled".to_owned())
        }) as pr_app::presenters::recovery_window::RetryFn
    });
    let dismiss_journal = journal.clone();
    let dismiss =
        Some(
            Box::new(move |items: &[JournalEntry]| dismiss_journal.dismiss(items).map_err(|error| error.to_string()))
                as pr_app::presenters::recovery_window::DismissFn,
        );
    let allow_permanent_delete = services.settings_store.clone().map(|store| {
        Arc::new(move || store.current().allow_permanent_delete_without_recycle_bin)
            as pr_core::file_actions::recovery_retry::AllowPermanentDelete
    });
    // Rust-only (R4b): the checker follows the same sidecar switch and Recycle Bin as the retry.
    let mut checker = RecoveryFileCheck::new(services.file_system.clone());
    if let Some(service) = services.recovery_retry.clone() {
        if let Some(recycle_bin) = service.recycle_bin() {
            checker = checker.with_recycle_bin(recycle_bin);
        }
        checker = checker.with_carry_sidecars(Arc::new(move || service.carries_sidecars()));
    }
    RecoveryWindowOptions {
        retry,
        dismiss,
        checker: Arc::new(checker),
        allow_permanent_delete,
        current_time_text,
    }
}

/// The finish of a text box: what was typed after Apply.
fn prepared_text_prompt(dialog: TextPromptDialog) -> PreparedDialog<Option<String>> {
    let native = dialog.native().clone();
    PreparedDialog::new(
        native,
        Box::new(move |id| if id == ID_OK { dialog.value() } else { None }),
    )
}
