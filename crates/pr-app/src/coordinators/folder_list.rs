//! Rust-only (workspace plan W12): the current folder among its sibling folders, listed on a worker with
//! `get_sorted_siblings` (one listing of the parent; no sibling is opened and no photo is counted). UI-thread object: the
//! worker only calls `report`, and the UI thread hands the event back to [`FolderListCoordinator::complete`].

use std::sync::Arc;

use pr_core::catalog::sorting::get_sorted_siblings;
use pr_core::text::dotnet_path::{PathError, get_file_name, get_full_path, trim_ending_directory_separator};
use pr_core::text::eq_ignore_case;

use crate::coordinators::latest_job::LatestJob;
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::misc::app_log::AppLog;

/// Full paths of the sibling folders of a folder, in display order.
pub type FolderLister = Arc<dyn Fn(&str) -> Result<Vec<String>, PathError> + Send + Sync>;

/// The production lister: `get_sorted_siblings`.
pub fn sibling_lister() -> FolderLister {
    Arc::new(|folder: &str| get_sorted_siblings(folder, Some(AppLog::global())))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderRow {
    pub path: String,
    /// The folder name; the whole path for a root.
    pub name: String,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderList {
    /// The folder as it was asked for.
    pub folder: String,
    pub rows: Vec<FolderRow>,
}

/// Blocking: worker threads only. When the lister finds nothing (a root, or a parent that cannot be read) the list holds
/// the folder itself, so the current folder is always shown.
pub fn list_folders(folder: &str, lister: &FolderLister) -> Result<FolderList, PathError> {
    let full = get_full_path(folder)?;
    let target = trim_ending_directory_separator(&full);
    let mut paths = lister(&full)?;
    if paths.is_empty() {
        paths.push(target.to_owned());
    }
    let rows = paths
        .into_iter()
        .map(|path| {
            let current = eq_ignore_case(trim_ending_directory_separator(&path), target);
            let name = match get_file_name(&path) {
                "" => path.clone(),
                name => name.to_owned(),
            };
            FolderRow { path, name, current }
        })
        .collect();
    Ok(FolderList {
        folder: folder.to_owned(),
        rows,
    })
}

/// The answer of one job.
#[derive(Debug)]
pub struct FolderListEvent {
    ticket: u64,
    result: Option<FolderList>,
}

#[derive(Debug)]
pub struct FolderListCoordinator {
    jobs: LatestJob<String>,
    /// The folder asked for and the ticket of its job.
    wanted: Option<(String, u64)>,
    current: Option<FolderList>,
    /// The job of `wanted` has answered.
    answered: bool,
}

impl FolderListCoordinator {
    /// `report` is called on the worker thread.
    pub fn new(
        lister: FolderLister,
        runner: Arc<dyn BackgroundRunner>,
        report: impl Fn(FolderListEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            jobs: LatestJob::new(
                "PhotoReviewRs.Folders",
                runner,
                move |folder: String, ticket, cancel| {
                    let result = if cancel.is_canceled() {
                        None
                    } else {
                        catch_job(
                            || match list_folders(&folder, &lister) {
                                Ok(list) => Some(list),
                                Err(error) => {
                                    AppLog::global().error(&format!("Folder list failed for {folder}: {error}"), None);
                                    None
                                }
                            },
                            |text| {
                                AppLog::global().error(&format!("Folder list failed: {text}"), None);
                                None
                            },
                        )
                    };
                    report(FolderListEvent { ticket, result });
                },
            ),
            wanted: None,
            current: None,
            answered: false,
        }
    }

    /// The folder of the session; pass `Some` only while the section is visible. A new folder drops the old list at once
    /// (no wrong mark) and lists again; `None` or a blank path clears. True when the shown list was dropped.
    pub fn want(&mut self, folder: Option<&str>) -> bool {
        let Some(folder) = folder.filter(|folder| !folder.chars().all(|c| c == ' ')) else {
            return self.clear();
        };
        if self
            .wanted
            .as_ref()
            .is_some_and(|(wanted, _)| eq_ignore_case(wanted, folder))
        {
            return false;
        }
        let dropped = self.current.take().is_some();
        let ticket = self.jobs.submit(folder.to_owned());
        self.wanted = Some((folder.to_owned(), ticket));
        self.answered = false;
        dropped
    }

    /// Takes the answer of a job; a stale one is ignored. True when [`current`](Self::current) changed.
    pub fn complete(&mut self, event: FolderListEvent) -> bool {
        if self.wanted.as_ref().is_none_or(|(_, ticket)| *ticket != event.ticket) {
            return false;
        }
        self.answered = true;
        let changed = self.current != event.result;
        self.current = event.result;
        changed
    }

    /// A list was asked for and its job has not answered yet.
    pub fn is_listing(&self) -> bool {
        self.wanted.is_some() && !self.answered
    }

    /// The list to draw.
    pub fn current(&self) -> Option<&FolderList> {
        self.current.as_ref()
    }

    /// The section was hidden: cancels the job and drops the list, so showing it again lists again. True when a list was
    /// shown.
    pub fn clear(&mut self) -> bool {
        self.jobs.clear();
        self.wanted = None;
        self.current.take().is_some()
    }
}
