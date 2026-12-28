//! Rust-only (no C# counterpart): watching a folder for new files.
//!
//! [`FolderLooker`] is one look at the folder; [`FolderWatch`] repeats it on a thread of its own, woken by a change
//! notification and at least every five seconds (network shares do not always notify). Files are only listed, asked for
//! their attributes and briefly opened for reading with every share mode, so the program writing them is not
//! disturbed; readiness comes from the stable size and time ([`pr_core::output::arrivals`]), not from the open.

use std::fs;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use pr_core::output::arrivals::{Check, Listed, Tracker};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FindCloseChangeNotification,
    FindFirstChangeNotificationW, FindNextChangeNotification,
};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::PCWSTR;

/// Longest time between two looks.
const IDLE: Duration = Duration::from_secs(5);
/// Time between two looks while a file is on its way.
const BUSY: Duration = Duration::from_millis(750);
/// Shortest time between two looks: a file being written notifies continuously.
const MIN_GAP: Duration = Duration::from_millis(250);

/// `FILE_ATTRIBUTE_OFFLINE`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`
/// (as `pr-shell` `composition/cloud_files.rs`): opening such a file would download it.
const CLOUD_ONLY: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchEvent {
    /// A new file of the folder, completely written.
    Arrived(Check),
    /// The folder cannot be listed. Sent once until it can be listed again; the watch goes on.
    Failed(io::ErrorKind),
}

/// The state of one followed folder between looks. Reads files: never for the UI thread.
#[derive(Debug)]
pub struct FolderLooker {
    folder: PathBuf,
    raw_enabled: bool,
    webp_heic_enabled: bool,
    video_enabled: bool,
    /// `None` until the folder was listed once: that listing is what was there at the start.
    tracker: Option<Tracker>,
    failed: bool,
}

impl FolderLooker {
    pub fn new(folder: PathBuf, raw_enabled: bool, webp_heic_enabled: bool, video_enabled: bool) -> Self {
        Self {
            folder,
            raw_enabled,
            webp_heic_enabled,
            video_enabled,
            tracker: None,
            failed: false,
        }
    }

    /// Lists the folder at `now` (any monotonic origin) and returns what is new. `stop` ends the look early; a
    /// listing it cut short is thrown away.
    pub fn look(&mut self, now: Duration, stop: &AtomicBool) -> Vec<WatchEvent> {
        let listing_started = Instant::now();
        let listing = match list(&self.folder, self.tracker.as_ref(), stop) {
            Ok(Some(listing)) => listing,
            Ok(None) => return Vec::new(),
            Err(error) => {
                let first = !std::mem::replace(&mut self.failed, true);
                return first.then(|| WatchEvent::Failed(error.kind())).into_iter().collect();
            }
        };
        let listed = now.saturating_add(listing_started.elapsed());
        self.failed = false;
        let Some(tracker) = self.tracker.as_mut() else {
            self.tracker = Some(Tracker::new(
                &listing,
                self.raw_enabled,
                self.webp_heic_enabled,
                self.video_enabled,
            ));
            return Vec::new();
        };
        let mut events = Vec::new();
        for check in tracker.seen(&listing, now, listed) {
            if stop.load(Ordering::Acquire) {
                break;
            }
            // std opens with GENERIC_READ and FILE_SHARE_READ | WRITE | DELETE; the handle is dropped at once.
            if fs::File::open(self.folder.join(check.name())).is_ok() {
                tracker.opened(&check);
                events.push(WatchEvent::Arrived(check));
            }
        }
        events
    }

    /// Whether the last listing failed.
    pub fn failed(&self) -> bool {
        self.failed
    }

    /// Whether another look should follow quickly.
    pub fn busy(&self, now: Duration) -> bool {
        !self.failed && self.tracker.as_ref().is_some_and(|tracker| tracker.busy(now))
    }
}

/// The files of `folder`, or `None` when `stop` was set meanwhile. Any error fails the whole listing: a partial one
/// would forget files.
fn list(folder: &Path, tracker: Option<&Tracker>, stop: &AtomicBool) -> io::Result<Option<Vec<Listed>>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        // Each entry may cost a round trip to a share, and dropping the watch waits for this thread.
        if stop.load(Ordering::Acquire) {
            return Ok(None);
        }
        let entry = entry?;
        let mut metadata = entry.metadata()?;
        if metadata.is_dir() {
            continue;
        }
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let cloud_only = metadata.file_attributes() & CLOUD_ONLY != 0;
        // NTFS updates the size and time in a folder listing late while a file is open for writing; asking the file
        // itself gives the current ones.
        if !cloud_only
            && tracker.is_some_and(|tracker| tracker.wants(&name))
            && let Ok(current) = fs::symlink_metadata(entry.path())
        {
            metadata = current;
        }
        files.push(Listed {
            // Size 0 is never ready, and the name stays known.
            size: if cloud_only { 0 } else { metadata.len() },
            modified: metadata.modified()?,
            name,
        });
    }
    Ok(Some(files))
}

#[derive(Debug)]
struct Stop {
    /// Manual reset; wakes the thread.
    event: OwnedHandle,
    flag: AtomicBool,
}

impl Stop {
    fn new() -> io::Result<Self> {
        // SAFETY: no security attributes and no name; the new event is owned by the returned value only.
        let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }.map_err(io::Error::other)?;
        // SAFETY: `event` is a valid handle that nothing else closes.
        let event = unsafe { OwnedHandle::from_raw_handle(event.0) };
        Ok(Self {
            event,
            flag: AtomicBool::new(false),
        })
    }

    fn handle(&self) -> HANDLE {
        HANDLE(self.event.as_raw_handle())
    }

    fn request(&self) {
        self.flag.store(true, Ordering::Release);
        // SAFETY: the event is open as long as `self`.
        let _ = unsafe { SetEvent(self.handle()) };
    }
}

/// A change notification of one folder.
struct Notification(HANDLE);

impl Notification {
    fn open(folder: &Path) -> Option<Self> {
        let wide: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        // SAFETY: `wide` is NUL-terminated and lives across the call; the handle is closed once, on drop.
        unsafe { FindFirstChangeNotificationW(PCWSTR(wide.as_ptr()), false, filter) }
            .ok()
            .map(Self)
    }
}

impl Drop for Notification {
    fn drop(&mut self) {
        // SAFETY: the handle came from FindFirstChangeNotificationW and is closed only here.
        let _ = unsafe { FindCloseChangeNotification(self.0) };
    }
}

fn milliseconds(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX - 1)
}

fn run(mut looker: FolderLooker, stop: &Stop, on_event: &dyn Fn(WatchEvent)) {
    let started = Instant::now();
    let mut notification = None;
    loop {
        // Opened before the look, so that nothing falls between the two.
        if notification.is_none() {
            notification = Notification::open(&looker.folder);
        }
        let looked = Instant::now();
        for event in looker.look(started.elapsed(), &stop.flag) {
            if stop.flag.load(Ordering::Acquire) {
                return;
            }
            on_event(event);
        }
        if looker.failed() {
            // A held handle would keep a deleted folder from going away.
            notification = None;
        }
        // SAFETY: the stop event is open as long as `stop`.
        if unsafe { WaitForSingleObject(stop.handle(), milliseconds(MIN_GAP)) } == WAIT_OBJECT_0 {
            return;
        }
        let interval = if looker.busy(started.elapsed()) { BUSY } else { IDLE };
        let timeout = milliseconds(interval.saturating_sub(looked.elapsed()));
        let mut handles = vec![stop.handle()];
        handles.extend(notification.as_ref().map(|change| change.0));
        // SAFETY: the stop event and the notification handle stay open during the wait.
        let woken = unsafe { WaitForMultipleObjects(&handles, false, timeout) };
        if woken == WAIT_OBJECT_0 {
            return;
        }
        if woken == WAIT_TIMEOUT {
            continue;
        }
        // Signalled (or the wait failed): arm it again, or drop it and open a new one at the next look.
        let armed = woken.0 == WAIT_OBJECT_0.0 + 1
            && notification.as_ref().is_some_and(|change| {
                // SAFETY: the handle is an open change notification.
                unsafe { FindNextChangeNotification(change.0) }.is_ok()
            });
        if !armed {
            notification = None;
        }
    }
}

/// A folder followed on its own thread until dropped.
#[derive(Debug)]
pub struct FolderWatch {
    stop: Arc<Stop>,
    thread: Option<JoinHandle<()>>,
}

impl FolderWatch {
    /// Starts following the folder of `looker`. A new looker takes what the folder holds at its first look, on the
    /// watch thread, as already there. `on_event` runs on that thread: it should only hand the event on, and must not
    /// drop the watch.
    pub fn start(looker: FolderLooker, on_event: impl Fn(WatchEvent) + Send + 'static) -> io::Result<Self> {
        let stop = Arc::new(Stop::new()?);
        let for_thread = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("folder-watch".to_owned())
            .spawn(move || run(looker, &for_thread, &on_event))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.stop.request();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
