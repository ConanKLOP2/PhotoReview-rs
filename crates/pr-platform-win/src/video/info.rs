//! Rust-only (no C# counterpart): the properties of a video file, read by the Windows property system, and the
//! workers that ask the shell (shared with [`thumbnail`](super::thumbnail)).
//!
//! The shell runs third-party handlers, which may hang or read slowly, so every call runs on a worker of
//! [`ShellWorkers`] and the caller waits for it: never call a source on the UI thread. The property store and the shell
//! item are released before an answer is given.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::os::windows::fs::MetadataExt;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use pr_app::video::{VideoFailure, VideoInfo, VideoInfoSource};
use pr_core::text::ignore_case_key;
use pr_core::time::DateTimeUtc;
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Storage::EnhancedStorage::{
    PKEY_Media_DateEncoded, PKEY_Media_Duration, PKEY_Video_Compression, PKEY_Video_FourCC, PKEY_Video_FrameHeight,
    PKEY_Video_FrameRate, PKEY_Video_FrameWidth, PKEY_Video_Orientation,
};
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PropVariantToFileTime, PropVariantToGUID, PropVariantToUInt32, PropVariantToUInt64,
};
use windows::Win32::System::Variant::PSTF_UTC;
use windows::Win32::UI::Shell::PropertiesSystem::{GPS_DEFAULT, IPropertyStore, SHGetPropertyStoreFromParsingName};
use windows::core::PCWSTR;

use crate::culture::utc_to_local;
use crate::shell_startup::apartment::StaApartment;

/// How long a started call may take before its worker is given up.
const CALL_LIMIT: Duration = Duration::from_secs(10);
/// A lost worker is not replaced, so this is also the most that can be lost.
const WORKERS: usize = 2;
/// Paths of this many UTF-16 units or more need the extended form.
const MAX_PATH: usize = 260;
/// `FILE_ATTRIBUTE_OFFLINE`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`
/// (as `pr-shell` `composition/cloud_files.rs`): opening such a file would download it.
const CLOUD_ONLY: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;
/// The last 96 bits of a Media Foundation subtype GUID made from a FourCC.
const FOURCC_GUID_TAIL: u128 = 0x0000_0010_8000_00aa_0038_9b71;

type Delivery = Box<dyn FnOnce() + Send>;
type Work = Box<dyn FnOnce(usize) -> Delivery + Send>;

struct Job {
    id: u64,
    key: String,
    work: Work,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    /// The job each worker is in, with its path key.
    running: [Option<(u64, String)>; WORKERS],
    lost: [bool; WORKERS],
    /// Jobs queued or running per path key.
    held: HashMap<String, usize>,
    last_id: u64,
    closed: bool,
}

impl State {
    fn all_lost(&self) -> bool {
        self.lost.iter().all(|lost| *lost)
    }

    fn release(&mut self, key: &str) {
        if let Some(count) = self.held.get_mut(key) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.held.remove(key);
            }
        }
    }

    fn is_running(&self, key: &str) -> bool {
        self.running.iter().flatten().any(|(_, running)| running == key)
    }

    /// Whether a lost worker is still in a call for `key`.
    fn is_stuck(&self, key: &str) -> bool {
        self.lost
            .iter()
            .zip(&self.running)
            .any(|(lost, job)| *lost && job.as_ref().is_some_and(|(_, running)| running == key))
    }

    /// The oldest queued job whose path no worker is on: a file that hangs its handler takes one worker, not both.
    fn next_job(&mut self) -> Option<Job> {
        let at = self.queue.iter().position(|job| !self.is_running(&job.key))?;
        self.queue.remove(at)
    }

    /// Marks `worker` lost. The queued jobs for its path, or all of them when no worker is left, are dropped, which
    /// answers their callers.
    fn lose(&mut self, worker: usize) {
        self.lost[worker] = true;
        let all = self.all_lost();
        let stuck = self.running[worker].as_ref().map(|(_, key)| key.clone());
        let (dropped, kept): (VecDeque<Job>, VecDeque<Job>) = std::mem::take(&mut self.queue)
            .into_iter()
            .partition(|job| all || stuck.as_ref() == Some(&job.key));
        self.queue = kept;
        for job in dropped {
            self.release(&job.key);
        }
    }
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `false` when the worker is already past the job, so its answer is on the way.
    fn give_up(&self, worker: usize, job: u64) -> bool {
        let mut state = self.lock();
        if state.running[worker]
            .as_ref()
            .is_none_or(|(running, _)| *running != job)
        {
            return false;
        }
        state.lose(worker);
        self.changed.notify_all();
        true
    }

    fn serve(&self, worker: usize) {
        let _apartment = StaApartment::enter().ok();
        let mut state = self.lock();
        while !state.lost[worker] {
            let Some(job) = state.next_job() else {
                if state.closed && state.queue.is_empty() {
                    return;
                }
                state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            state.running[worker] = Some((job.id, job.key.clone()));
            drop(state);
            let deliver = (job.work)(worker);
            state = self.lock();
            state.running[worker] = None;
            state.release(&job.key);
            self.changed.notify_all();
            drop(state);
            deliver();
            state = self.lock();
        }
    }
}

enum Answer<T> {
    Started(usize),
    Done(T),
}

/// The two threads the video sources ask the shell on. A call that is not back after 10 s leaves its worker to itself;
/// with both lost every later call fails. One path has one call at a time, and none while a lost worker is on it.
/// Make one and give it to both sources.
pub struct ShellWorkers {
    shared: Arc<Shared>,
}

impl ShellWorkers {
    pub fn new() -> Self {
        let shared = Arc::new(Shared::default());
        for worker in 0..WORKERS {
            let served = Arc::clone(&shared);
            let spawned = thread::Builder::new()
                .name(format!("video-shell-{worker}"))
                .spawn(move || served.serve(worker));
            if spawned.is_err() {
                shared.lock().lose(worker);
            }
        }
        Self { shared }
    }

    /// Whether a call for `path` is queued or running, a lost one included: the shell may hold the file.
    pub fn in_flight(&self, path: &str) -> bool {
        self.shared.lock().held.contains_key(&ignore_case_key(path))
    }

    /// Waits until no call for `path` is left; `false` when one still is after `timeout`.
    pub fn wait_released(&self, path: &str, timeout: Duration) -> bool {
        let key = ignore_case_key(path);
        let (state, _) = self
            .shared
            .changed
            .wait_timeout_while(self.shared.lock(), timeout, |state| state.held.contains_key(&key))
            .unwrap_or_else(PoisonError::into_inner);
        !state.held.contains_key(&key)
    }

    /// Runs `work` for `path` on a worker and waits for it; `None` when the worker was given up, a given up one is
    /// still on `path`, or none is left.
    pub(super) fn run<T: Send + 'static>(&self, path: &str, work: impl FnOnce() -> T + Send + 'static) -> Option<T> {
        self.run_within(path, CALL_LIMIT, work)
    }

    /// The `limit` counts from the start of the work, not the time spent queued.
    fn run_within<T: Send + 'static>(
        &self,
        path: &str,
        limit: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (answers, inbox) = mpsc::channel();
        let key = ignore_case_key(path);
        let id = {
            let mut state = self.shared.lock();
            if state.all_lost() || state.is_stuck(&key) {
                return None;
            }
            state.last_id = state.last_id.wrapping_add(1);
            let id = state.last_id;
            *state.held.entry(key.clone()).or_default() += 1;
            let work: Work = Box::new(move |worker: usize| -> Delivery {
                // A caller that gave up has dropped the inbox: nothing to tell.
                let _ = answers.send(Answer::Started(worker));
                let value = work();
                Box::new(move || {
                    let _ = answers.send(Answer::Done(value));
                })
            });
            state.queue.push_back(Job { id, key, work });
            self.shared.changed.notify_all();
            id
        };
        let Ok(Answer::Started(worker)) = inbox.recv() else {
            return None;
        };
        match inbox.recv_timeout(limit) {
            Ok(Answer::Done(value)) => Some(value),
            Ok(Answer::Started(_)) => None,
            // Disconnected: the work panicked and took the worker with it.
            Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
                if self.shared.give_up(worker, id) {
                    return None;
                }
                match inbox.recv() {
                    Ok(Answer::Done(value)) => Some(value),
                    _ => None,
                }
            }
        }
    }
}

impl Default for ShellWorkers {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ShellWorkers {
    /// Idle workers end; a hung one is not waited for.
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.changed.notify_all();
    }
}

impl fmt::Debug for ShellWorkers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellWorkers").finish_non_exhaustive()
    }
}

/// Whether the shell may be asked about `path`: a file that is there and would not be downloaded by opening it.
/// Reads the attributes only.
pub(super) fn askable(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| may_open(found.is_dir(), found.file_attributes()))
}

fn may_open(is_dir: bool, attributes: u32) -> bool {
    !is_dir && attributes & CLOUD_ONLY == 0
}

/// `path` as given to the shell, NUL-terminated. A long one gets the extended form; the shell may refuse that, and the
/// file then has no answer.
pub(super) fn shell_path(path: &str) -> Vec<u16> {
    let long = path.encode_utf16().count() >= MAX_PATH && !path.starts_with(r"\\?\");
    let (prefix, rest) = match (long, path.strip_prefix(r"\\")) {
        (true, Some(share)) => (r"\\?\UNC\", share),
        (true, None) => (r"\\?\", path),
        (false, _) => ("", path),
    };
    prefix.encode_utf16().chain(rest.encode_utf16()).chain([0]).collect()
}

/// `PKEY_Media_Duration`: 100 ns units.
fn duration_of(ticks: u64) -> Duration {
    Duration::from_nanos(ticks.saturating_mul(100))
}

/// `PKEY_Video_FrameRate`: frames per 1000 seconds.
fn fps_of(frames_per_1000_s: u32) -> f64 {
    f64::from(frames_per_1000_s) / 1000.0
}

/// `PKEY_Video_Orientation` in degrees; anything but a quarter turn counts as none.
fn rotation_of(degrees: u32) -> u16 {
    match degrees % 360 {
        90 => 90,
        180 => 180,
        270 => 270,
        _ => 0,
    }
}

/// The name of a codec from the subtype GUID (`PKEY_Video_Compression`), else from `PKEY_Video_FourCC`; an unknown one
/// is its FourCC, empty when there is none to show.
fn codec_name(compression: Option<u128>, four_cc: u32) -> String {
    let from_guid = compression
        .filter(|guid| guid & (u128::MAX >> 32) == FOURCC_GUID_TAIL)
        .and_then(|guid| u32::try_from(guid >> 96).ok());
    let code = from_guid.filter(|code| *code > 0xFFFF).unwrap_or(four_cc).to_le_bytes();
    let name = match &code.map(|byte| byte.to_ascii_uppercase()) {
        b"H264" | b"AVC1" => "H.264",
        b"HEVC" | b"HVC1" | b"HEV1" | b"H265" => "HEVC",
        b"AV01" => "AV1",
        b"VP90" | b"VP09" => "VP9",
        b"APCH" | b"APCN" | b"APCS" | b"APCO" | b"AP4H" | b"AP4X" => "ProRes",
        b"MP4V" | b"MP4S" | b"M4S2" => "MPEG-4",
        b"WMV1" | b"WMV2" | b"WMV3" | b"WVC1" => "WMV",
        b"MJPG" | b"JPEG" => "Motion JPEG",
        _ if code.iter().all(|byte| byte.is_ascii_graphic() || *byte == b' ') => {
            return code
                .iter()
                .map(|byte| char::from(*byte))
                .collect::<String>()
                .trim_end()
                .to_owned();
        }
        _ => "",
    };
    name.to_owned()
}

/// `PKEY_Media_DateEncoded` (a UTC FILETIME, zero when absent) as the wall-clock time `to_local` gives. A capture time
/// is the camera's wall-clock time (`ExifMeta::captured`); a camera that stores local time in the UTC field of its
/// container is therefore shown shifted by the zone offset.
fn captured_local(filetime: u64, to_local: impl Fn(DateTimeUtc) -> DateTimeUtc) -> Option<DateTimeUtc> {
    if filetime == 0 {
        return None;
    }
    DateTimeUtc::from_filetime(filetime).map(to_local)
}

fn value_of(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<PROPVARIANT> {
    // SAFETY: `store` is a live property store of this thread and `key` a live PROPERTYKEY; the returned variant owns
    // its memory and clears it when dropped.
    unsafe { store.GetValue(key) }.ok()
}

/// Zero when the property is absent or not a number.
fn number_of(store: &IPropertyStore, key: &PROPERTYKEY) -> u32 {
    value_of(store, key)
        // SAFETY: the variant is initialised and lives through the call.
        .and_then(|value| unsafe { PropVariantToUInt32(&value) }.ok())
        .unwrap_or(0)
}

fn read_info(path: &str) -> Result<VideoInfo, VideoFailure> {
    let wide = shell_path(path);
    // SAFETY: `wide` is NUL-terminated and outlives the call; no bind context is passed.
    let store: IPropertyStore = unsafe { SHGetPropertyStoreFromParsingName(PCWSTR(wide.as_ptr()), None, GPS_DEFAULT) }
        .map_err(|_| VideoFailure::Unsupported)?;
    let ticks = value_of(&store, &PKEY_Media_Duration)
        // SAFETY: the variant is initialised and lives through the call.
        .and_then(|value| unsafe { PropVariantToUInt64(&value) }.ok())
        .unwrap_or(0);
    let compression = value_of(&store, &PKEY_Video_Compression)
        // SAFETY: the variant is initialised and lives through the call.
        .and_then(|value| unsafe { PropVariantToGUID(&value) }.ok())
        .map(|guid| guid.to_u128());
    let encoded = value_of(&store, &PKEY_Media_DateEncoded)
        // SAFETY: the variant is initialised and lives through the call.
        .and_then(|value| unsafe { PropVariantToFileTime(&value, PSTF_UTC) }.ok())
        .map_or(0, |time| {
            u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime)
        });
    let info = VideoInfo {
        duration: duration_of(ticks),
        width: number_of(&store, &PKEY_Video_FrameWidth),
        height: number_of(&store, &PKEY_Video_FrameHeight),
        fps: fps_of(number_of(&store, &PKEY_Video_FrameRate)),
        codec: codec_name(compression, number_of(&store, &PKEY_Video_FourCC)),
        rotation: rotation_of(number_of(&store, &PKEY_Video_Orientation)),
        captured_local: captured_local(encoded, utc_to_local),
    };
    // Any file has a property store; without a picture size or a length it is not a video Windows can read.
    if info.duration.is_zero() && (info.width == 0 || info.height == 0) {
        return Err(VideoFailure::Unsupported);
    }
    Ok(info)
}

/// [`VideoInfoSource`] over the shell's property system.
#[derive(Debug)]
pub struct ShellVideoInfo {
    workers: Arc<ShellWorkers>,
}

impl ShellVideoInfo {
    pub fn new(workers: Arc<ShellWorkers>) -> Self {
        Self { workers }
    }
}

impl VideoInfoSource for ShellVideoInfo {
    /// A file that is missing, cloud-only or not answered in time is [`VideoFailure::Io`].
    fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure> {
        let owned = path.to_owned();
        self.workers
            .run(path, move || {
                if !askable(&owned) {
                    return Err(VideoFailure::Io);
                }
                read_info(&owned)
            })
            .unwrap_or(Err(VideoFailure::Io))
    }
}

#[cfg(test)]
mod tests {
    use windows::Win32::Media::MediaFoundation::MFVideoFormat_H264;

    use super::*;

    /// Longer than any healthy call of these tests takes.
    const AMPLE: Duration = Duration::from_secs(60);

    fn instant(text: &str) -> DateTimeUtc {
        DateTimeUtc::parse_json(text).expect("a time").0
    }

    fn filetime(text: &str) -> u64 {
        let since_1601 = instant(text).ticks() - instant("1601-01-01T00:00:00Z").ticks();
        u64::try_from(since_1601).expect("after 1601")
    }

    #[test]
    fn duration_and_rate_use_the_units_of_the_property_system() {
        assert_eq!(duration_of(15_000_000), Duration::from_millis(1500));
        assert_eq!(duration_of(0), Duration::ZERO);
        assert!((fps_of(29_970) - 29.97).abs() < 1e-9);
        assert!(fps_of(0).abs() < f64::EPSILON);
        assert_eq!([0, 90, 180, 270, 450, 45].map(rotation_of), [0, 90, 180, 270, 90, 0]);
    }

    #[test]
    fn codec_names_come_from_the_subtype_guid_then_the_fourcc() {
        let four_cc = |text: &[u8; 4]| u32::from_le_bytes(*text);
        assert_eq!(codec_name(Some(MFVideoFormat_H264.to_u128()), 0), "H.264");
        assert_eq!(codec_name(None, four_cc(b"hvc1")), "HEVC");
        assert_eq!(codec_name(None, four_cc(b"av01")), "AV1");
        assert_eq!(codec_name(None, four_cc(b"VP90")), "VP9");
        assert_eq!(codec_name(None, four_cc(b"apcn")), "ProRes");
        assert_eq!(codec_name(None, four_cc(b"mp4v")), "MPEG-4");
        assert_eq!(codec_name(None, four_cc(b"WVC1")), "WMV");
        assert_eq!(codec_name(None, four_cc(b"mjpg")), "Motion JPEG");
        assert_eq!(codec_name(None, four_cc(b"xyz ")), "xyz");
        assert_eq!(codec_name(None, 0), "");
        // A GUID outside the FourCC family is not read as one.
        assert_eq!(codec_name(Some(0x3436_3248_1111_0010_8000_00aa_0038_9b71), 0), "");
    }

    #[test]
    fn date_encoded_is_converted_with_the_zone_of_that_day() {
        // Central Europe 2026: summer time from 29 March 01:00 UTC to 25 October 01:00 UTC.
        let zone = |utc: DateTimeUtc| {
            let summer = utc >= instant("2026-03-29T01:00:00Z") && utc < instant("2026-10-25T01:00:00Z");
            let hours = if summer { 2 } else { 1 };
            utc.checked_add_ticks(hours * 3600 * pr_core::time::TICKS_PER_SECOND)
                .expect("in range")
        };
        let local = |text: &str| captured_local(filetime(text), zone);
        assert_eq!(local("2026-03-29T00:59:59Z"), Some(instant("2026-03-29T01:59:59")));
        assert_eq!(local("2026-03-29T01:00:00Z"), Some(instant("2026-03-29T03:00:00")));
        assert_eq!(local("2026-10-25T01:00:00Z"), Some(instant("2026-10-25T02:00:00")));
        assert_eq!(captured_local(0, zone), None);
    }

    #[test]
    fn cloud_only_and_missing_files_are_not_asked() {
        for attribute in [0x1000, 0x0004_0000, 0x0040_0000] {
            assert!(!may_open(false, attribute | 0x20), "{attribute:#x}");
        }
        assert!(may_open(false, 0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x400));
        assert!(!may_open(true, 0x10));
        let root = pr_test_support::TempRoot::new("video-askable");
        let present = root.path().join("here.mp4");
        std::fs::write(&present, b"x").expect("a file");
        assert!(askable(&present.to_string_lossy()));
        assert!(!askable(&root.path().join("none.mp4").to_string_lossy()));
        assert!(!askable(&root.path().to_string_lossy()));
    }

    #[test]
    fn only_a_long_path_gets_the_extended_form() {
        let text = |wide: Vec<u16>| String::from_utf16(&wide).expect("text");
        assert_eq!(text(shell_path(r"C:\v\a.mp4")), "C:\\v\\a.mp4\0");
        let name = "n".repeat(300);
        assert_eq!(text(shell_path(&format!(r"C:\{name}"))), format!("\\\\?\\C:\\{name}\0"));
        assert_eq!(
            text(shell_path(&format!(r"\\srv\{name}"))),
            format!("\\\\?\\UNC\\srv\\{name}\0")
        );
        assert_eq!(
            text(shell_path(&format!(r"\\?\C:\{name}"))),
            format!("\\\\?\\C:\\{name}\0")
        );
    }

    #[test]
    fn a_call_is_answered_and_releases_its_path() {
        let workers = ShellWorkers::new();
        assert_eq!(workers.run_within("a.mp4", AMPLE, || 7), Some(7));
        assert!(!workers.in_flight("a.mp4"));
        assert!(workers.wait_released("a.mp4", Duration::ZERO));
    }

    /// A call that stays in its work until the returned sender is used or dropped; the limit is over at once.
    fn hang(workers: &ShellWorkers, path: &str) -> mpsc::Sender<()> {
        let (release, gate) = mpsc::channel::<()>();
        let answer = workers.run_within(path, Duration::ZERO, move || {
            let _ = gate.recv();
        });
        assert_eq!(answer, None);
        release
    }

    #[test]
    fn a_hung_call_loses_its_worker_and_holds_its_file_until_it_returns() {
        let workers = ShellWorkers::new();
        let release = hang(&workers, "A.mp4");
        assert!(workers.in_flight("a.MP4"));
        assert!(!workers.wait_released("a.mp4", Duration::ZERO));
        assert_eq!(
            workers.run_within("b.mp4", AMPLE, || 2),
            Some(2),
            "the other worker goes on"
        );
        drop(release);
        assert!(workers.wait_released("a.mp4", AMPLE));
    }

    #[test]
    fn a_hung_file_is_not_asked_again_and_leaves_the_other_worker() {
        let workers = ShellWorkers::new();
        let release = hang(&workers, "A.mp4");
        assert_eq!(workers.run_within("a.MP4", AMPLE, || 1), None);
        assert_eq!(workers.run_within("b.mp4", AMPLE, || 2), Some(2));
        drop(release);
        assert!(workers.wait_released("a.mp4", AMPLE));
    }

    fn queued(id: u64, key: &str) -> Job {
        Job {
            id,
            key: key.to_owned(),
            work: Box::new(|_: usize| -> Delivery { Box::new(|| {}) }),
        }
    }

    #[test]
    fn a_path_is_on_one_worker_at_a_time_and_its_queue_goes_with_a_lost_one() {
        let mut state = State {
            running: [Some((1, "a".to_owned())), None],
            ..State::default()
        };
        state.held.insert("a".to_owned(), 2);
        state.held.insert("b".to_owned(), 1);
        state.queue.extend([queued(2, "a"), queued(3, "b")]);
        assert_eq!(state.next_job().map(|job| job.id), Some(3));
        assert!(state.next_job().is_none());
        assert!(!state.is_stuck("a"));
        state.lose(0);
        assert!(state.is_stuck("a") && !state.is_stuck("b"));
        assert!(state.queue.is_empty());
        assert_eq!(state.held.get("a"), Some(&1), "the running call still holds its file");
    }

    #[test]
    fn with_both_workers_lost_every_call_fails() {
        let workers = ShellWorkers::new();
        let first = hang(&workers, "a.mp4");
        let second = hang(&workers, "b.mp4");
        assert_eq!(workers.run_within("c.mp4", AMPLE, || 3), None);
        assert!(!workers.in_flight("c.mp4"));
        drop((first, second));
        assert!(workers.wait_released("a.mp4", AMPLE));
        assert!(workers.wait_released("b.mp4", AMPLE));
        assert_eq!(
            workers.run_within("c.mp4", AMPLE, || 3),
            None,
            "a late worker is not taken back"
        );
    }

    #[test]
    fn queued_jobs_are_dropped_when_the_last_worker_is_lost() {
        let mut state = State {
            lost: [true, false],
            ..State::default()
        };
        state.held.insert("q".to_owned(), 1);
        state.queue.push_back(queued(1, "q"));
        state.lose(1);
        assert!(state.queue.is_empty() && state.held.is_empty());
    }
}
