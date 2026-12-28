//! Rust-only (no C# counterpart): photos that arrive in a followed folder.
//!
//! Pure bookkeeping over successive folder listings. A new photo becomes a [`Check`] once two looks at least
//! [`SETTLE`] apart saw the same size and modification time, counted from the end of the first listing to the start
//! of the later one; the caller then tries to open it and confirms with [`Tracker::opened`]. An unconfirmed
//! file is offered again at the next look.
//!
//! Temporary names (starting with `.` or `~`, ending with `~`, `.tmp`, `.part`) are never reported. A size of 0 is
//! never ready, which is also how the caller holds back a file it must not open (cloud only).

use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime};

use crate::catalog::types::{get_extension, is_listed_media};
use crate::text::dotnet_path::get_file_name_without_extension;
use crate::text::{eq_ignore_case, ignore_case_key};

/// How long size and modification time must stay the same.
pub const SETTLE: Duration = Duration::from_millis(700);

/// A file that stays unready longer than this no longer asks for fast looks.
const BUSY_LIMIT: Duration = Duration::from_secs(60);

/// One file of a folder listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub size: u64,
    pub modified: SystemTime,
}

/// A file that has settled, by file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    Photo(String),
    /// The `.xmp` of a photo already reported: `<base>.xmp` or `<photo name>.xmp`.
    Sidecar(String),
}

impl Check {
    pub fn name(&self) -> &str {
        match self {
            Self::Photo(name) | Self::Sidecar(name) => name,
        }
    }
}

#[derive(Debug)]
enum State {
    /// There at the start.
    Known,
    Pending {
        size: u64,
        modified: SystemTime,
        since: Duration,
    },
    Reported {
        name: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Photo,
    Sidecar,
}

#[derive(Debug)]
pub struct Tracker {
    raw_enabled: bool,
    webp_heic_enabled: bool,
    video_enabled: bool,
    /// By [`ignore_case_key`] of the name; only photos and sidecars are kept.
    files: HashMap<String, State>,
}

impl Tracker {
    /// `start` is the folder as it is when following begins: none of it is reported.
    pub fn new(start: &[Listed], raw_enabled: bool, webp_heic_enabled: bool, video_enabled: bool) -> Self {
        let mut tracker = Self {
            raw_enabled,
            webp_heic_enabled,
            video_enabled,
            files: HashMap::new(),
        };
        tracker.files = start
            .iter()
            .filter(|file| tracker.kind(&file.name).is_some())
            .map(|file| (ignore_case_key(&file.name), State::Known))
            .collect();
        tracker
    }

    fn kind(&self, name: &str) -> Option<Kind> {
        let extension = get_extension(name);
        if name.starts_with(['.', '~'])
            || name.ends_with('~')
            || eq_ignore_case(extension, ".tmp")
            || eq_ignore_case(extension, ".part")
        {
            None
        } else if eq_ignore_case(extension, ".xmp") {
            Some(Kind::Sidecar)
        } else if is_listed_media(name, self.raw_enabled, self.webp_heic_enabled, self.video_enabled) {
            Some(Kind::Photo)
        } else {
            None
        }
    }

    /// Whether the size and time of `name` still matter, so that the caller should read them freshly.
    pub fn wants(&self, name: &str) -> bool {
        self.kind(name).is_some()
            && !matches!(
                self.files.get(&ignore_case_key(name)),
                Some(State::Known | State::Reported { .. })
            )
    }

    /// One complete listing of the folder, made between `began` and `ended` (any monotonic origin). A file was read
    /// somewhere in that span, so the wait runs from `ended` of one listing to `began` of a later one. A name that is
    /// gone is forgotten; do not call this for a folder that could not be listed. Returns the files to try to open, in
    /// listing order.
    pub fn seen(&mut self, listing: &[Listed], began: Duration, ended: Duration) -> Vec<Check> {
        let mut present = HashSet::with_capacity(listing.len());
        let mut settled = Vec::new();
        for file in listing {
            let Some(kind) = self.kind(&file.name) else {
                continue;
            };
            let key = ignore_case_key(&file.name);
            present.insert(key.clone());
            let fresh = State::Pending {
                size: file.size,
                modified: file.modified,
                since: ended,
            };
            let state = self.files.entry(key).or_insert(fresh);
            let State::Pending { size, modified, since } = state else {
                continue;
            };
            // A clock that stepped back starts the wait again.
            if *size != file.size || *modified != file.modified || began < *since {
                (*size, *modified, *since) = (file.size, file.modified, ended);
            } else if file.size > 0 && began.saturating_sub(*since) >= SETTLE {
                settled.push((kind, file.name.as_str()));
            }
        }
        self.files.retain(|key, _| present.contains(key));

        // What a sidecar may be named after: a reported photo, with or without its extension.
        let mut owners = HashSet::new();
        if settled.iter().any(|(kind, _)| *kind == Kind::Sidecar) {
            for state in self.files.values() {
                if let State::Reported { name } = state
                    && self.kind(name) == Some(Kind::Photo)
                {
                    owners.insert(ignore_case_key(name));
                    owners.insert(ignore_case_key(get_file_name_without_extension(name)));
                }
            }
        }
        settled
            .into_iter()
            .filter_map(|(kind, name)| match kind {
                Kind::Photo => Some(Check::Photo(name.to_owned())),
                Kind::Sidecar => owners
                    .contains(&ignore_case_key(get_file_name_without_extension(name)))
                    .then(|| Check::Sidecar(name.to_owned())),
            })
            .collect()
    }

    /// The file of `check` could be opened: it is reported and not offered again while it stays in the folder.
    pub fn opened(&mut self, check: &Check) {
        if let Some(state) = self.files.get_mut(&ignore_case_key(check.name())) {
            *state = State::Reported {
                name: check.name().to_owned(),
            };
        }
    }

    /// Whether some file may become ready soon, so that looking again quickly is worth it.
    pub fn busy(&self, now: Duration) -> bool {
        self.files.values().any(|state| {
            matches!(state, State::Pending { size, since, .. } if *size > 0 && now.saturating_sub(*since) < BUSY_LIMIT)
        })
    }
}
