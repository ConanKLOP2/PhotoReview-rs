//! Rust-only (no C# counterpart): the worker of an import.
//!
//! The view model runs [`scan_job`], asks its form ([`ImportForm`]), runs [`plan_job`] and then one [`copy_job`] per
//! file, each under its own turn of the file-action gate. A copy is a journaled Copy of `FileActionService` that
//! nothing records for Undo. The source is only read.

use std::io;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pr_core::abstractions::{FileSystem, FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_core::file_actions::service::FileActionService;
use pr_core::output::import_plan::{
    DateScheme, DestinationProblem, ImportFailure, ImportPlan, ImportSettings, PlanItem, SourceScan, check_destination,
    existing_ancestor, is_video, plan_import, same_bytes, scan_source,
};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;

use crate::localization::import_texts as texts;

/// Thread name of the import jobs.
pub const IMPORT_THREAD: &str = "PhotoReviewRs.Import";

/// How long one try waits for file actions held elsewhere, and how many tries there are (a minute).
const GATE_WAIT: Duration = Duration::from_millis(100);
const GATE_TRIES: u32 = 600;

/// What an import needs from the application. Every call runs on a worker.
pub trait ImportHost: Send + Sync {
    fn file_system(&self) -> Arc<dyn FileSystem>;

    fn file_actions(&self) -> Arc<FileActionService>;

    /// The camera's wall-clock time of a photo; `None` when the file does not tell.
    fn capture_date(&self, path: &str) -> Option<DateTimeUtc>;

    fn to_local(&self, utc: DateTimeUtc) -> DateTimeUtc;

    /// Bytes that may still be written into `folder`, which exists.
    fn free_bytes(&self, folder: &str) -> io::Result<u64>;

    fn load_settings(&self) -> ImportSettings;

    fn save_settings(&self, settings: &ImportSettings);

    /// Keeps the report of an import in a file of its own, whatever the logging setting, and returns its path.
    ///
    /// # Errors
    /// The file cannot be written.
    fn save_report(&self, text: &str) -> io::Result<String>;

    /// The file actions are held elsewhere: waits before try number `attempt`; `false` gives up.
    fn wait_for_file_actions(&self, attempt: u32, cancel: &CancelToken) -> bool {
        attempt < GATE_TRIES && !cancel.wait_timeout(GATE_WAIT)
    }
}

/// Lists the source and reads the stored settings. `Ok(None)`: cancelled.
///
/// # Errors
/// The source cannot be listed.
pub fn scan_job(
    host: &dyn ImportHost,
    source: &str,
    cancel: &CancelToken,
) -> Result<Option<(SourceScan, ImportSettings)>, String> {
    let scan = scan_source(host.file_system().as_ref(), source, cancel).map_err(|error| error.to_string())?;
    Ok(scan.map(|scan| (scan, host.load_settings())))
}

/// Why nothing is copied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanFailure {
    Canceled,
    Destination(DestinationProblem),
    NotEnoughSpace {
        needed: u64,
        free: u64,
    },
    /// The text of a panic.
    Broken(String),
}

/// What an import did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportTally {
    pub copied: usize,
    pub already_there: usize,
    /// Source path and the name it was copied under.
    pub renamed: Vec<(String, String)>,
    pub failed: Vec<(String, ImportFailure)>,
    /// Files left out on purpose, by extension.
    pub not_copied: Vec<(String, usize)>,
    /// Photos and videos in sub-folders that were not asked for.
    pub left_in_subfolders: usize,
    pub used_file_time: usize,
    /// Folders not listed on purpose.
    pub skipped_folders: Vec<String>,
    /// Folders or files that could not be read.
    pub unreadable: Vec<(String, String)>,
    /// Files a cancel left for later.
    pub not_processed: usize,
    /// Copies whose journal line could not be completed.
    pub journal_missed: usize,
}

/// The end of one [`copy_job`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyOutcome {
    Copied {
        journal_saved: bool,
    },
    Failed {
        failure: ImportFailure,
        /// The source folder is gone: the rest cannot be copied either.
        source_gone: bool,
    },
    /// Cancelled before the file was touched.
    Canceled,
}

/// A planned import and how far it is.
#[derive(Debug)]
pub struct ImportRun {
    plan: ImportPlan,
    /// Per planned copy: whether it was made.
    made: Vec<bool>,
    next: usize,
    tally: ImportTally,
}

impl ImportRun {
    #[must_use]
    pub fn new(plan: ImportPlan, skipped_folders: Vec<String>, unreadable: Vec<(String, String)>) -> Self {
        let tally = ImportTally {
            already_there: plan.already_there,
            failed: plan.failed.clone(),
            not_copied: plan
                .not_copied
                .iter()
                .map(|(extension, count)| (extension.clone(), *count))
                .collect(),
            left_in_subfolders: plan.left_in_subfolders,
            used_file_time: plan.used_file_time,
            skipped_folders,
            unreadable,
            ..ImportTally::default()
        };
        Self {
            made: vec![false; plan.copies.len()],
            plan,
            next: 0,
            tally,
        }
    }

    #[must_use]
    pub fn plan(&self) -> &ImportPlan {
        &self.plan
    }

    #[must_use]
    pub fn next_item(&self) -> Option<&PlanItem> {
        self.plan.copies.get(self.next)
    }

    /// Copies done so far, successful or not.
    #[must_use]
    pub fn done(&self) -> usize {
        self.next
    }

    /// The end of the copy of [`next_item`](Self::next_item).
    pub fn record(&mut self, outcome: CopyOutcome) {
        let Some(item) = self.plan.copies.get(self.next) else {
            return;
        };
        match outcome {
            CopyOutcome::Canceled => return,
            CopyOutcome::Copied { journal_saved } => {
                self.tally.copied += 1;
                if item.renamed {
                    self.tally.renamed.push((item.source.clone(), item.name.clone()));
                }
                if !journal_saved {
                    self.tally.journal_missed += 1;
                }
                if let Some(made) = self.made.get_mut(self.next) {
                    *made = true;
                }
            }
            CopyOutcome::Failed { failure, source_gone } => {
                self.tally.failed.push((item.source.clone(), failure));
                if source_gone {
                    let rest = self.plan.copies.iter().skip(self.next + 1);
                    self.tally
                        .failed
                        .extend(rest.map(|item| (item.source.clone(), ImportFailure::SourceGone)));
                    self.next = self.plan.copies.len();
                    return;
                }
            }
        }
        self.next += 1;
        self.skip_held_sidecars();
    }

    /// Passes over the sidecars whose photo or video was not copied, reporting them.
    fn skip_held_sidecars(&mut self) {
        while let Some(item) = self.plan.copies.get(self.next) {
            let made = |copy: &usize| self.made.get(*copy).copied().unwrap_or(false);
            if item.needs.iter().all(made) {
                return;
            }
            self.tally
                .failed
                .push((item.source.clone(), ImportFailure::PhotoFailed));
            self.next += 1;
        }
    }

    /// The report: copies not reached are counted, and a file equal to one that was not copied is not "there".
    #[must_use]
    pub fn finish(mut self) -> ImportTally {
        self.tally.not_processed += self.plan.copies.len().saturating_sub(self.next);
        for (source, copy) in &self.plan.duplicates {
            if self.made.get(*copy).copied().unwrap_or(false) {
                self.tally.already_there += 1;
            } else if *copy >= self.next {
                self.tally.not_processed += 1;
            } else {
                self.tally
                    .failed
                    .push((source.clone(), ImportFailure::DuplicateOfFailed));
            }
        }
        self.tally
    }
}

/// Names every copy and checks the destination and its free space. Writes the settings, nothing else.
///
/// # Errors
/// See [`PlanFailure`].
pub fn plan_job(
    host: &dyn ImportHost,
    scan: SourceScan,
    settings: &ImportSettings,
    cancel: &CancelToken,
) -> Result<ImportRun, PlanFailure> {
    let file_system = host.file_system();
    check_destination(file_system.as_ref(), &scan.root, &settings.destination).map_err(PlanFailure::Destination)?;
    host.save_settings(settings);
    let capture_date = |path: &str| (!is_video(path)).then(|| host.capture_date(path)).flatten();
    let plan = plan_import(
        file_system.as_ref(),
        &scan,
        settings,
        &capture_date,
        &|utc| host.to_local(utc),
        cancel,
    )
    .ok_or(PlanFailure::Canceled)?;
    // An unknown amount does not stop the import: each copy still fails on its own.
    let free =
        existing_ancestor(file_system.as_ref(), &settings.destination).and_then(|folder| host.free_bytes(&folder).ok());
    if let Some(free) = free.filter(|&free| free < plan.bytes) {
        return Err(PlanFailure::NotEnoughSpace {
            needed: plan.bytes,
            free,
        });
    }
    Ok(ImportRun::new(plan, scan.skipped, scan.unreadable))
}

/// Makes one planned copy, and with `verify` compares it with its source.
pub fn copy_job(
    host: &dyn ImportHost,
    source_root: &str,
    item: &PlanItem,
    verify: bool,
    cancel: &CancelToken,
) -> CopyOutcome {
    let service = host.file_actions();
    let mut attempt = 0;
    let result = loop {
        // A started copy is finished: cancel takes effect between files.
        let result = service.execute_copy_as(&item.source, &item.folder, &item.name, &CancelToken::none());
        if !result.rejected {
            break result;
        }
        attempt += 1;
        if cancel.is_canceled() || !host.wait_for_file_actions(attempt, cancel) {
            if cancel.is_canceled() {
                return CopyOutcome::Canceled;
            }
            break result;
        }
    };
    let file_system = host.file_system();
    let failed = |failure: ImportFailure| {
        let source_gone = !file_system.directory_exists(Path::new(source_root));
        // A failure that names a copy left behind is kept: the user has to look at that file.
        let failure = match failure {
            ImportFailure::Copy(_) if source_gone => ImportFailure::SourceGone,
            failure => failure,
        };
        CopyOutcome::Failed { failure, source_gone }
    };
    if !result.succeeded {
        return failed(ImportFailure::Copy(result.error.unwrap_or_default()));
    }
    if let Some(copy) = result.destination_path.as_deref().filter(|_| verify) {
        match same_bytes(file_system.as_ref(), &item.source, copy) {
            Ok(true) => {}
            Ok(false) => return failed(ImportFailure::Differs(copy.to_owned())),
            Err(error) => {
                return failed(ImportFailure::Unverified {
                    copy: copy.to_owned(),
                    error: error.to_string(),
                });
            }
        }
    }
    CopyOutcome::Copied {
        journal_saved: result.journal_persisted,
    }
}

const SOURCE: &str = "source";
const DESTINATION: &str = "destination";
const DATE: &str = "date";
const SUBFOLDERS: &str = "subfolders";
const VERIFY: &str = "verify";
const COUNT: &str = "count";

/// The option dialog of an import, over what the scan found.
#[derive(Debug, Clone)]
pub struct ImportForm {
    language: String,
    source: String,
    /// Count and size with sub-folders, and without.
    all: (usize, u64),
    top: (usize, u64),
    stored: ImportSettings,
}

impl ImportForm {
    #[must_use]
    pub fn new(language: &str, scan: &SourceScan, stored: ImportSettings) -> Self {
        Self {
            language: language.to_owned(),
            source: scan.root.clone(),
            all: scan.candidates(true),
            top: scan.candidates(false),
            stored,
        }
    }

    /// The settings `values` stand for; a missing value keeps the stored one.
    #[must_use]
    pub fn settings(&self, values: &FormValues) -> ImportSettings {
        ImportSettings {
            destination: values.text(DESTINATION).unwrap_or(&self.stored.destination).to_owned(),
            date_scheme: values
                .choice(DATE)
                .and_then(|index| DateScheme::ALL.get(index).copied())
                .unwrap_or(self.stored.date_scheme),
            subfolders: values.check(SUBFOLDERS).unwrap_or(self.stored.subfolders),
            verify: values.check(VERIFY).unwrap_or(self.stored.verify),
        }
    }

    fn count_note(&self, subfolders: bool) -> String {
        let (count, bytes) = if subfolders { self.all } else { self.top };
        texts::found(&self.language, count, bytes)
    }
}

fn field(id: &'static str, label: String, kind: FormFieldKind) -> FormField {
    FormField {
        id,
        label,
        kind,
        tab_group: String::new(),
    }
}

impl FormLogic for ImportForm {
    fn fields(&self) -> Vec<FormField> {
        let code = &self.language;
        vec![
            field(SOURCE, texts::source(code, &self.source), FormFieldKind::Note),
            field(COUNT, self.count_note(self.stored.subfolders), FormFieldKind::Note),
            field(DESTINATION, texts::destination(code), FormFieldKind::Folder),
            field(
                DATE,
                texts::date_folders(code),
                FormFieldKind::Choice {
                    items: vec![
                        texts::no_date_folder(code),
                        "yyyy-MM-dd".to_owned(),
                        r"yyyy\yyyy-MM-dd".to_owned(),
                    ],
                },
            ),
            field(SUBFOLDERS, texts::subfolders(code), FormFieldKind::Check),
            field(VERIFY, texts::verify(code), FormFieldKind::Check),
        ]
    }

    fn initial(&self) -> FormValues {
        let date = DateScheme::ALL
            .iter()
            .position(|&scheme| scheme == self.stored.date_scheme)
            .unwrap_or(0);
        FormValues::default()
            .with(DESTINATION, FormValue::Text(self.stored.destination.clone()))
            .with(DATE, FormValue::Choice(date))
            .with(SUBFOLDERS, FormValue::Check(self.stored.subfolders))
            .with(VERIFY, FormValue::Check(self.stored.verify))
    }

    fn state(&self, values: &FormValues) -> FormState {
        let settings = self.settings(values);
        let count = if settings.subfolders { self.all.0 } else { self.top.0 };
        let error = if count == 0 {
            Some(texts::nothing_found(&self.language))
        } else if settings.destination.trim().is_empty() {
            Some(texts::choose_destination(&self.language))
        } else {
            None
        };
        FormState {
            notes: vec![(COUNT, self.count_note(settings.subfolders))],
            error,
            ..FormState::default()
        }
    }

    fn accept_label(&self) -> String {
        texts::accept(&self.language)
    }
}
