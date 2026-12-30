//! Port of `PhotoReview.App.Shared/Coordinators/ImagePresenter.cs` lines 1 to 232 plus `UpdateCurrentImage`, `UpdateStatus`, `ResetFileIdentity` and the properties of lines 800 to 832 and 932. `ImagePresenter` is defined HERE; the other presenter files add `impl` blocks.
//! UI-thread only, no `async`: the C# `PresentAsync` task is a `Navigation` record resumed by [`ImagePresenter::pump`]; every worker completion carries the token and is dropped when `is_navigation_current(token)` is false (INV-1).
//! The presenter OWNS the sink, the compare view model and the zoom-detail loader; the catalog, settings, session and format context are lent per call in [`PresenterEnv`]. Mutators return [`PresenterChanges`] (a bit set).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::ops::{BitOr, BitOrAssign};
use std::sync::Arc;
use std::time::Instant;

use pr_core::abstractions::{FileStat, FileSystem, UiScheduler};
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::is_video_path;
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::io::navigation_stat::NavigationStatWorker;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::LoadingMode;
use pr_core::session::store::{SessionState, SessionStore};
use pr_core::session::writer::SessionWriter;
use pr_core::settings::app_settings::AppSettings;
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_imaging::cache::thumbnails::{ThumbnailCache, ThumbnailResult};
use pr_imaging::cache_key::ImageCacheKey;
use pr_imaging::decode_types::{DecodedImage, PlatformImage};
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::{LensProfile, ProfileState};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::Denoise;
use pr_imaging::service::{PreviewError, PreviewImage, PreviewImageService, PreviewResult};

use crate::coordinators::latest_job::LatestJob;
use crate::coordinators::traits::{IPreloadController, IPresentationSink};
use crate::coordinators::transition::ImageTransitionDecision;
use crate::coordinators::zoom_detail::{
    BackgroundRunner, CompletionInbox, IndicatorDelay, ThreadRunner, WakeFn, ZoomDetailLoader, same_platform_image,
};
use crate::misc::file_hash::{FileHashError, FileHasher};
use crate::video::{VideoInfo, VideoInfoSource, VideoThumbnailSource};
use crate::viewmodels::compare::CompareViewModel;
use crate::viewmodels::format::context::FormatContext;
use crate::viewmodels::survey::SurveyViewModel;

use crate::coordinators::develop::{DevelopLoader, Developed, EditLook, EditSource, Shown, ToneRenderer};
use crate::coordinators::lens_lookup::{LensAnswers, LensBackend};
use crate::coordinators::multi_detail::MultiDetailLoader;
use crate::coordinators::raw_sensor::{BaseValues, RawSensorBackend, RawState};

use super::compare_pair::{BusyRetryDelay, ComparePairCache, default_busy_retry_delay};
use super::missing::MissingRun;
use super::photo_info::{PhotoInfo, StatResult};
use super::present_a::{VIDEO_THREAD, VideoRequest, run_video_request};
use super::present_b::{CompareProgress, CompareStage, PresentFailure};
use super::survey::SurveyLoad;

/// A callback receiving a path (C# `Action<string>`): the presented hook and the `OriginalShown` measure hook.
pub type PathHook = Box<dyn FnMut(&str)>;

// ---- Public value types ----------------------------------------------------------------------------------------------------

/// Which presenter-owned properties changed during a call (the Rust form of the C# `PropertyChanged` the main view model raised from the sink callbacks). Combine with `|`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PresenterChanges(pub u32);

impl PresenterChanges {
    /// Nothing changed.
    pub const NONE: Self = Self(0);
    /// `CurrentImage` / `CurrentOriginalWidth` / `CurrentOriginalHeight` / `IsSameSourceSwap`.
    pub const CURRENT_IMAGE: Self = Self(1);
    /// `StatusText` / `StatusNeedsAttention`.
    pub const STATUS: Self = Self(2);
    /// `CurrentPhotoInfo`.
    pub const PHOTO_INFO: Self = Self(4);
    /// Anything the compare view model reports (it is owned by the presenter; read `compare()`).
    pub const COMPARE: Self = Self(8);
    /// `ZoomDetail.IsRawDecodeIndicatorVisible` flipped.
    pub const RAW_DECODE_INDICATOR: Self = Self(16);
    /// `CurrentPresentedPath`.
    pub const CURRENT_PATH: Self = Self(32);
    /// Rust-only (C6): anything the survey view model reports (read `survey()`).
    pub const SURVEY: Self = Self(64);

    /// True when every bit of `other` is set.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// True when no bit is set.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for PresenterChanges {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for PresenterChanges {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// The arguments of C# `PresentAsync(index, allowCompare = true, pathOverride = null, includeCaptureGroupInCompare = false)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresentRequest {
    pub index: i32,
    pub allow_compare: bool,
    pub path_override: Option<String>,
    pub include_capture_group_in_compare: bool,
}

impl PresentRequest {
    /// `PresentAsync(index)`: compare allowed, no override, capture group not forced into the compare.
    pub fn new(index: i32) -> Self {
        Self {
            index,
            allow_compare: true,
            path_override: None,
            include_capture_group_in_compare: false,
        }
    }
}

/// The synchronous `ArgumentException` of `PresentCoreAsync` (line 240).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentError {
    /// "The presentation path must belong to the selected catalog entry." (`pathOverride` is not a member of entry `index`).
    PathNotInEntry,
}

impl fmt::Display for PresentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("The presentation path must belong to the selected catalog entry.")
    }
}

impl std::error::Error for PresentError {}

/// Everything the presenter reads from the application for ONE call (instead of the C# long-lived references): the shared catalog
/// (UI-thread only, `&mut`), the settings value (C# `Func<AppSettings>`), the live session (C# `Func<SessionState?>`) and the format context for status
/// text (D-W8-4). Built by the main view model per call.
#[derive(Debug)]
pub struct PresenterEnv<'a> {
    pub catalog: &'a mut ReviewCatalog,
    pub settings: &'a AppSettings,
    pub session: Option<&'a mut SessionState>,
    pub format: FormatContext<'a>,
}

/// What the sink's image callback reads from the presenter at the moment of the call (C# `MainViewModel.NotifyCurrentImageChanged` reads
/// `_presenter.CurrentPresentedPath`, `IsSameSourceSwap`, `CurrentOriginalWidth/Height`). Passed to `IPresentationSink::set_current_image`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageChange<'a> {
    /// C# `CurrentPresentedPath`.
    pub presented_path: Option<&'a str>,
    /// C# `CurrentOriginalWidth`: 0 when no image.
    pub original_width: i32,
    /// C# `CurrentOriginalHeight`: 0 when no image.
    pub original_height: i32,
    /// C# `IsSameSourceSwap`: true only during a zoom-detail swap of the SAME source.
    pub is_same_source_swap: bool,
    /// Rust-only (D14): the clockwise quarter turns (0 to 3) from the picture that was on screen to this one; 0 unless
    /// `is_same_source_swap`.
    pub quarter_turns: i32,
}

/// Construction arguments of [`ImagePresenter::new`] (the C# constructor parameters minus the catalog, the settings and the session getters, which are per-call, and minus the compare view model).
pub struct ImagePresenterDeps {
    pub clock: Arc<GenerationClock>,
    pub preview_service: Arc<PreviewImageService>,
    pub thumbnail_cache: Arc<ThumbnailCache>,
    pub preload: Arc<dyn IPreloadController>,
    /// C# `FileHashService` (the compare hash source); `Arc<dyn FileHasher>` so tests block or cancel a hash.
    pub hasher: Arc<dyn FileHasher>,
    pub metrics: Arc<ReviewMetrics>,
    pub session_store: Option<Arc<SessionStore>>,
    pub session_writer: Option<Arc<SessionWriter>>,
    pub sink: Box<dyn IPresentationSink>,
    /// C# `IFileSystem? fileSystem`; `None` = `PhysicalFileSystem` (C# `new FileInfo(path)`).
    pub file_system: Option<Arc<dyn FileSystem>>,
    /// C# `Action<string>? onPresentedHook`.
    pub on_presented_hook: Option<PathHook>,
    /// C# `IUiScheduler? uiScheduler`: the Rust form of `YieldAsync` is `post`. `None` = no yields (synchronous steps, tests).
    pub ui_scheduler: Option<Arc<dyn UiScheduler>>,
    /// C# `busyRetryDelay`; `None` = `default_busy_retry_delay()`.
    pub busy_retry_delay: Option<BusyRetryDelay>,
    /// Runs the worker waits (preview, thumbnail, dimensions, compare, hashes, indicator); `None` = `ThreadRunner`.
    pub runner: Option<Arc<dyn BackgroundRunner>>,
    /// C# `StatWorker` test seam; `None` = `NavigationStatWorker::shared().clone()`.
    pub stat_worker: Option<NavigationStatWorker>,
    /// Called on any thread after a completion was queued; the shell posts `pump` to the UI thread from it.
    pub wake: WakeFn,
    /// C# `ZoomDetail.IndicatorDelay` test seam; `None` = the 300 ms default.
    pub indicator_delay: Option<IndicatorDelay>,
}

impl fmt::Debug for ImagePresenterDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePresenterDeps").finish_non_exhaustive()
    }
}

// ---- Internal protocol (visible to the other files of this module) -----------------------------------------------------------

/// Rust-only: what the presenter shows a video with. Both sources block and are only called on workers.
#[derive(Clone)]
pub struct VideoPresentSources {
    pub info: Arc<dyn VideoInfoSource>,
    pub thumbnails: Arc<dyn VideoThumbnailSource>,
    /// The longest side of the current decode box, read on the UI thread at each present; 0 = unbounded.
    pub max_side: Arc<dyn Fn() -> u32 + Send + Sync>,
}

impl fmt::Debug for VideoPresentSources {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoPresentSources").finish_non_exhaustive()
    }
}

/// Rust-only: what the worker of a video present found.
#[derive(Default)]
pub(super) struct VideoOutcome {
    /// `None` when the info could not be read.
    pub(super) info: Option<VideoInfo>,
    /// The poster, or the placeholder that stands for it, with its size.
    pub(super) picture: Option<(PlatformImage, i32, i32)>,
    /// The file is gone.
    pub(super) missing: bool,
}

/// The settings read ONCE per present (C# `var settings = _getSettings()` after the initial stat, line 369) and reused by every later step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PresentSettings {
    pub(super) loading_mode: LoadingMode,
    pub(super) compare_size_enabled: bool,
    pub(super) compare_hash_enabled: bool,
    pub(super) keep_zoom: bool,
}

/// C# `initialEntry.Length` / `LastWriteUtc` after the catalog refresh (the entry object itself is not kept).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct EntryMetadata {
    pub(super) length: Option<i64>,
    pub(super) last_write_utc: Option<pr_core::time::DateTimeUtc>,
}

/// The thumbnail-versus-preview race of step 4 (C# `Task.WhenAny`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ThumbnailRace {
    /// No thumbnail was requested (RAM hit, preview already in flight, or not Preview mode).
    NotStarted,
    /// A thumbnail is being loaded; its event is accepted.
    Pending,
    /// The thumbnail event was handled (shown or nothing to show); later thumbnail events are dropped.
    Shown,
    /// The preview won first; a later thumbnail event is dropped.
    Abandoned,
}

/// Which wait of the present is open (the `await` the C# method is suspended at).
// Every variant names the `await` it is suspended at; the shared prefix is the point (sibling units match on these names).
#[allow(clippy::enum_variant_names)]
#[derive(Debug)]
pub(super) enum Phase {
    /// Line 296: the initial stat.
    AwaitInitialStat,
    /// Lines 411 / 467: the viewer preview (and maybe the thumbnail).
    AwaitPreview { race: ThumbnailRace },
    /// Line 582: the post-frame yield.
    AwaitFrameYield,
    /// Line 591: the original-dimension lookup.
    AwaitDimensions,
    /// Line 598: the refresh stat.
    AwaitRefreshStat,
    /// `CompareViewModel.LoadAsync` awaits.
    AwaitCompare(CompareProgress),
    /// Line 659: the stat that re-checks a stale FileNotFound.
    AwaitRecheckStat,
    /// Rust-only: the info and poster of a video.
    AwaitVideo,
}

/// The suspended awaits of a superseded `PresentAsync`. Only event identities are retained; payloads (notably decoded pixels) are dropped.
#[derive(Debug)]
pub(super) enum RetiredWait {
    Stat(StatPurpose),
    ThumbnailOrPreview,
    Preview,
    FrameYield,
    Dimensions,
    ComparePreviews { left: bool, right: bool },
    CompareSizes,
    CompareHashes { left: bool, right: bool },
    Video,
}

impl RetiredWait {
    /// Returns true when this completion resumes the awaited continuation to its next await or return.
    fn observes(&mut self, event: &PresenterEvent) -> bool {
        match (self, event) {
            (
                Self::Stat(expected),
                PresenterEvent::Stat { purpose, .. } | PresenterEvent::StatAbandoned { purpose, .. },
            ) => expected == purpose,
            (Self::ThumbnailOrPreview, PresenterEvent::Thumbnail { .. } | PresenterEvent::Preview { .. }) => true,
            (Self::Preview, PresenterEvent::Preview { .. }) => true,
            (
                Self::FrameYield,
                PresenterEvent::FrameYielded {
                    purpose: YieldPurpose::PostFrame,
                    ..
                },
            ) => true,
            (Self::Dimensions, PresenterEvent::Dimensions { .. }) => true,
            (Self::ComparePreviews { left, right }, PresenterEvent::ComparePreview { side, .. }) => {
                match side {
                    CompareSide::Left => *left = false,
                    CompareSide::Right => *right = false,
                }
                !*left && !*right
            }
            (Self::CompareSizes, PresenterEvent::CompareSizes { .. }) => true,
            (Self::Video, PresenterEvent::Video { .. }) => true,
            (Self::CompareHashes { left, right }, PresenterEvent::CompareHash { side, .. }) => {
                match side {
                    CompareSide::Left => *left = false,
                    CompareSide::Right => *right = false,
                }
                !*left && !*right
            }
            _ => false,
        }
    }
}

fn retire_wait_chain(
    waits: &mut std::collections::HashMap<i64, RetiredWait>,
    parents_by_child: &mut std::collections::HashMap<i64, i64>,
    child: i64,
) {
    let mut completed = child;
    while let Some(parent) = parents_by_child.remove(&completed) {
        waits.remove(&parent);
        completed = parent;
    }
}

/// The locals of one `PresentCoreAsync` call that live across an `await`. No `Debug`: `PreviewImage` is a trait object.
pub(super) struct Navigation {
    /// `_clock.NextNavigation()` of this present.
    pub(super) token: i64,
    /// The request; `index` is rebased on the catalog (line 478).
    pub(super) request: PresentRequest,
    /// `pathOverride ?? catalog.PathAt(index)`.
    pub(super) path: String,
    /// C# `previousNavigationPath`.
    pub(super) previous_navigation_path: Option<String>,
    /// C# `staleNotFoundRetries` (at most 3).
    pub(super) stale_not_found_retries: u8,
    /// C# `viewerDecodeToken`: a CLONE taken at the start (INV-1 / APP-P01: never re-read from the shared field).
    pub(super) viewer_cancel: CancelToken,
    /// C# `presentStopwatch`.
    pub(super) started: Instant,
    /// C# `perf`.
    pub(super) perf: bool,
    pub(super) phase: Phase,
    /// C# `initialSize` (`initialStat.Length`).
    pub(super) initial_size: i64,
    pub(super) initial_entry: Option<EntryMetadata>,
    pub(super) current_key: Option<ImageCacheKey>,
    pub(super) settings: Option<PresentSettings>,
    pub(super) ram_ready: bool,
    /// The stat of the initial `Found` outcome (the thumbnail key reuses it).
    pub(super) initial_stat: Option<pr_core::abstractions::FileStat>,
    /// The decoded preview shown by step 5.
    pub(super) image: Option<PreviewImage>,
    /// The original dimensions for the status line (`None` = unknown).
    pub(super) original_dimensions: Option<(i32, i32)>,
    /// C# `!ramReady && HasInflightPreview(key)` at the RAM lookup (the thumbnail is requested only when no preview is in flight).
    pub(super) has_inflight: bool,
    /// C# `perfPathId` (`PhotoReviewPerf.PathId(path)`, empty unless `perf`).
    pub(super) perf_path_id: String,
    /// C# `perfStat`: `Stopwatch.GetTimestamp()` before the initial stat (0 unless `perf`).
    pub(super) perf_stat_start: i64,
    /// C# `perfThumb`: timestamp when the thumbnail was requested (0 unless `perf`).
    pub(super) perf_thumb_start: i64,
    /// C# `perfAssigned`: timestamp right after the preview was assigned (0 unless `perf`).
    pub(super) perf_assigned: i64,
    /// C# `perfCompare`: timestamp when the compare branch started (0 unless `perf`).
    pub(super) perf_compare_start: i64,
    /// C# `perfDims`: timestamp when the original-dimension lookup started (0 unless `perf` and not Original mode).
    pub(super) perf_dims_start: i64,
    /// The failure whose stale-NotFound recheck stat is in flight (`Phase::AwaitRecheckStat`): the persisted-failure branch reports it.
    pub(super) pending_failure: Option<PresentFailure>,
}

/// Which continuation a stat event resumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatPurpose {
    Initial,
    Refresh,
    Recheck,
    NextForMissing,
}

/// Why the next frame callback was requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum YieldPurpose {
    /// The deferred preload kick of `DeferNextPreloadKick` for `index`.
    DeferredKick { index: i32 },
    /// The post-frame yield before the status bookkeeping (line 582).
    PostFrame,
}

/// Which partner of a compare pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CompareSide {
    Left,
    Right,
}

/// Worker-to-UI completions of the presenter. Each carries the token of the present (or missing run) that requested it.
pub(super) enum PresenterEvent {
    Stat {
        token: i64,
        purpose: StatPurpose,
        result: StatResult,
    },
    /// The stat worker dropped a canceled queued closure (or caught its panic); never implies a missing file.
    StatAbandoned {
        token: i64,
        purpose: StatPurpose,
        panicked: bool,
    },
    Thumbnail {
        token: i64,
        result: ThumbnailResult,
    },
    Preview {
        token: i64,
        result: PreviewResult,
    },
    FrameYielded {
        token: i64,
        purpose: YieldPurpose,
    },
    Dimensions {
        token: i64,
        result: Result<Option<(i32, i32)>, PreviewError>,
    },
    ComparePreview {
        token: i64,
        side: CompareSide,
        /// The compare view model keeps `DecodedImage`s, so the worker converts the viewer preview of the partner.
        result: Result<Arc<DecodedImage>, PreviewError>,
    },
    CompareSizes {
        token: i64,
        left: Option<i64>,
        right: Option<i64>,
    },
    CompareHash {
        token: i64,
        side: CompareSide,
        result: Result<String, FileHashError>,
    },
    /// Rust-only (C6): one survey preview; `token` is the survey's own.
    SurveyPreview {
        token: i64,
        path: String,
        result: Result<Arc<DecodedImage>, PreviewError>,
    },
    /// Rust-only: the info and poster of a video.
    Video {
        token: i64,
        outcome: VideoOutcome,
    },
}

impl PresenterEvent {
    fn token(&self) -> i64 {
        match self {
            Self::Stat { token, .. }
            | Self::StatAbandoned { token, .. }
            | Self::Thumbnail { token, .. }
            | Self::Preview { token, .. }
            | Self::FrameYielded { token, .. }
            | Self::Dimensions { token, .. }
            | Self::ComparePreview { token, .. }
            | Self::CompareSizes { token, .. }
            | Self::CompareHash { token, .. }
            | Self::SurveyPreview { token, .. }
            | Self::Video { token, .. } => *token,
        }
    }
}

// ---- The presenter -------------------------------------------------------------------------------------------------------

/// C# `ImagePresenter`: coordinates the whole presentation of an image (`PresentAsync`, `RemoveMissingCatalogItemAsync`), the placeholder
/// thumbnail, vanished images, preload kicks, the compare integration and the session save; keeps INV-1 (a stale frame never overwrites
/// a newer one).
pub struct ImagePresenter {
    pub(super) clock: Arc<GenerationClock>,
    pub(super) preview_service: Arc<PreviewImageService>,
    pub(super) thumbnail_cache: Arc<ThumbnailCache>,
    pub(super) preload: Arc<dyn IPreloadController>,
    pub(super) compare: CompareViewModel,
    pub(super) hasher: Arc<dyn FileHasher>,
    pub(super) metrics: Arc<ReviewMetrics>,
    pub(super) session_store: Option<Arc<SessionStore>>,
    pub(super) session_writer: Option<Arc<SessionWriter>>,
    pub(super) sink: Box<dyn IPresentationSink>,
    pub(super) file_system: Arc<dyn FileSystem>,
    pub(super) on_presented_hook: Option<PathHook>,
    pub(super) original_shown_hook: Option<PathHook>,
    pub(super) ui_scheduler: Option<Arc<dyn UiScheduler>>,
    pub(super) busy_retry_delay: BusyRetryDelay,
    pub(super) runner: Arc<dyn BackgroundRunner>,
    pub(super) stat_worker: NavigationStatWorker,
    pub(super) inbox: CompletionInbox<PresenterEvent>,
    pub(super) zoom_detail: ZoomDetailLoader,
    /// Rust-only (C4): the full-resolution images of the Compare cells.
    pub(super) multi_detail: MultiDetailLoader,
    /// Rust-only (R7b): see [`ImagePresenter::keep_compare_selection`].
    pub(super) keep_selection_at: Option<i32>,
    /// Rust-only (E3): shows edited photos with their edit; idle until [`ImagePresenter::set_develop`].
    pub(super) develop: DevelopLoader,
    pub(super) compare_cache: ComparePairCache,
    /// Rust-only (C6): the survey view and its loads (`None` while it is closed).
    pub(super) survey: SurveyViewModel,
    pub(super) survey_load: Option<SurveyLoad>,
    /// C# `_viewerDecodeCts`: the token of the present in progress; replaced (and the old one cancelled) by every new present.
    pub(super) viewer_decode_cancel: Option<CancelToken>,
    /// The present in progress (its locals), `None` when idle or while a handler owns it.
    pub(super) navigation: Option<Navigation>,
    /// Suspended PresentAsync continuations whose Navigation was superseded. C# counts them until their awaited continuation observes completion.
    pub(super) retired_waits: std::collections::HashMap<i64, RetiredWait>,
    /// Reverse links for nested `PresentCoreAsync` retries and missing-next child presents.
    pub(super) retired_parent_by_child: std::collections::HashMap<i64, i64>,
    /// The `RemoveMissingCatalogItemAsync` run in progress.
    pub(super) missing: Option<MissingRun>,
    /// C# `_presentedFilePath`: the file anchoring the displayed bitmap (crossfade decision).
    pub(super) presented_file_path: Option<String>,
    /// Rust-only (R7b): photos this folder load rewrites (XMP inside a JPEG), by `ignore_case_key`: a decode that says
    /// their source changed is asked again instead of shown as a failure.
    pub(super) rewriting: HashSet<String>,
    /// Rust-only (R7b): how often a survey cell of one of them was asked again.
    pub(super) survey_reloads: HashMap<String, u8>,
    /// Rust-only: without them a video is shown as a placeholder.
    pub(super) video_sources: Option<VideoPresentSources>,
    pub(super) video_job: LatestJob<VideoRequest>,
    /// Rust-only: what was read about the videos of this folder load, by `ignore_case_key`.
    pub(super) video_infos: HashMap<String, VideoInfo>,
    /// C# `_currentNavigationPath` (= `CurrentPresentedPath`).
    pub(super) current_navigation_path: Option<String>,
    /// C# `_infoWhileOriginalShown`.
    pub(super) info_while_original_shown: Option<PhotoInfo>,
    pub(super) current_image: Option<PlatformImage>,
    pub(super) current_original_width: i32,
    pub(super) current_original_height: i32,
    /// Rust-only (E7): the look of an image on screen that is cropped, turned or straightened; `current_original_*`
    /// already are its size.
    pub(super) shown_look: Option<EditLook>,
    /// Rust-only (D16): Develop is open, so an edited RAW is shown from its full decode, as an export reads it.
    pub(super) develop_open: bool,
    pub(super) is_same_source_swap: bool,
    pub(super) status_text: String,
    pub(super) status_needs_attention: bool,
    /// Rust only: the status line reports a failed image (the overlay tints it).
    pub(super) status_is_error: bool,
    pub(super) last_present_started_from_ram: bool,
    pub(super) defer_next_preload_kick: bool,
    /// Rust-only (W8): a presented photo keeps its preload kick until [`ImagePresenter::release_preload_kick`].
    pub(super) hold_preload_kick: bool,
    /// The kick held back: token, index and the path the navigation came from.
    pub(super) held_kick: Option<(i64, i32, Option<String>)>,
    pub(super) current_photo_info: Option<PhotoInfo>,
    /// Changes accumulated by the current call; taken by the public entry points.
    pub(super) changes: PresenterChanges,
}

impl fmt::Debug for ImagePresenter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePresenter")
            .field("current_navigation_path", &self.current_navigation_path)
            .field("status_text", &self.status_text)
            .field("busy", &(self.navigation.is_some() || self.missing.is_some()))
            .finish_non_exhaustive()
    }
}

impl ImagePresenter {
    /// C# constructor. Stores the dependencies, builds the `ZoomDetailLoader` and the inbox, starts nothing, reads no file, decodes nothing.
    /// The C# `ArgumentNullException` checks have no Rust form (non-null by type).
    pub fn new(deps: ImagePresenterDeps, compare: CompareViewModel) -> Self {
        let ImagePresenterDeps {
            clock,
            preview_service,
            thumbnail_cache,
            preload,
            hasher,
            metrics,
            session_store,
            session_writer,
            sink,
            file_system,
            on_presented_hook,
            ui_scheduler,
            busy_retry_delay,
            runner,
            stat_worker,
            wake,
            indicator_delay,
        } = deps;
        let runner: Arc<dyn BackgroundRunner> = runner.unwrap_or_else(|| Arc::new(ThreadRunner));
        let mut zoom_detail = ZoomDetailLoader::new(
            Arc::clone(&preview_service),
            Arc::clone(&clock),
            Arc::clone(&runner),
            Arc::clone(&wake),
        );
        if let Some(delay) = indicator_delay {
            zoom_detail = zoom_detail.with_indicator_delay(delay);
        }
        let file_system: Arc<dyn FileSystem> = file_system.unwrap_or_else(|| Arc::new(PhysicalFileSystem));
        let multi_detail = MultiDetailLoader::new(Arc::clone(&preview_service), Arc::clone(&runner), Arc::clone(&wake));
        let develop = DevelopLoader::new(Arc::clone(&preview_service), Arc::clone(&runner), Arc::clone(&wake));
        let video_job = LatestJob::new(VIDEO_THREAD, Arc::clone(&runner), run_video_request);
        Self {
            clock,
            preview_service,
            thumbnail_cache,
            preload,
            compare,
            hasher,
            metrics,
            session_store,
            session_writer,
            sink,
            file_system,
            on_presented_hook,
            original_shown_hook: None,
            ui_scheduler,
            busy_retry_delay: busy_retry_delay.unwrap_or_else(default_busy_retry_delay),
            runner,
            stat_worker: stat_worker.unwrap_or_else(|| NavigationStatWorker::shared().clone()),
            inbox: CompletionInbox::new(wake),
            zoom_detail,
            multi_detail,
            keep_selection_at: None,
            develop,
            compare_cache: ComparePairCache::new(),
            survey: SurveyViewModel::default(),
            survey_load: None,
            viewer_decode_cancel: None,
            navigation: None,
            retired_waits: std::collections::HashMap::new(),
            retired_parent_by_child: std::collections::HashMap::new(),
            missing: None,
            presented_file_path: None,
            rewriting: HashSet::new(),
            survey_reloads: HashMap::new(),
            video_sources: None,
            video_job,
            video_infos: HashMap::new(),
            current_navigation_path: None,
            info_while_original_shown: None,
            current_image: None,
            current_original_width: 0,
            current_original_height: 0,
            shown_look: None,
            develop_open: false,
            is_same_source_swap: false,
            status_text: String::new(),
            status_needs_attention: false,
            status_is_error: false,
            last_present_started_from_ram: false,
            defer_next_preload_kick: false,
            hold_preload_kick: false,
            held_kick: None,
            current_photo_info: None,
            changes: PresenterChanges::NONE,
        }
    }

    // ---- C# properties ----

    /// C# `Compare`.
    pub fn compare(&self) -> &CompareViewModel {
        &self.compare
    }

    /// Mutable access for the main view model (C# shares the instance: `Select`, `Toggle`, `SelectLeft`, ...).
    pub fn compare_mut(&mut self) -> &mut CompareViewModel {
        &mut self.compare
    }

    /// C# `Clock`.
    pub fn clock(&self) -> &Arc<GenerationClock> {
        &self.clock
    }

    /// C# `Sink` (the shell hooks the concrete sink through it).
    pub fn sink_mut(&mut self) -> &mut dyn IPresentationSink {
        self.sink.as_mut()
    }

    /// C# `CurrentImage`.
    pub fn current_image(&self) -> Option<&PlatformImage> {
        self.current_image.as_ref()
    }

    /// C# `CurrentPresentedPath` (= `_currentNavigationPath`).
    pub fn current_presented_path(&self) -> Option<&str> {
        self.current_navigation_path.as_deref()
    }

    /// Rust only: a present has not put its preview (or its failure) on screen yet. The work after the preview (status
    /// line, dimensions, compare partner) does not count.
    pub fn is_current_photo_loading(&self) -> bool {
        self.navigation.as_ref().is_some_and(|nav| {
            self.clock.is_navigation_current(nav.token)
                && matches!(
                    nav.phase,
                    Phase::AwaitInitialStat | Phase::AwaitPreview { .. } | Phase::AwaitRecheckStat | Phase::AwaitVideo
                )
        })
    }

    /// Rust-only: the file the image on screen belongs to. It differs from [`Self::current_presented_path`] while the
    /// next photo loads.
    pub fn presented_file_path(&self) -> Option<&str> {
        self.presented_file_path.as_deref()
    }

    /// C# `CurrentOriginalWidth`.
    pub fn current_original_width(&self) -> i32 {
        self.current_original_width
    }

    /// C# `CurrentOriginalHeight`.
    pub fn current_original_height(&self) -> i32 {
        self.current_original_height
    }

    /// C# `IsSameSourceSwap`.
    pub fn is_same_source_swap(&self) -> bool {
        self.is_same_source_swap
    }

    /// C# `StatusText`.
    pub fn status_text(&self) -> &str {
        &self.status_text
    }

    /// C# `StatusNeedsAttention`.
    pub fn status_needs_attention(&self) -> bool {
        self.status_needs_attention
    }

    /// Rust only, no C# counterpart: the current status line reports an image that failed to decode.
    pub fn status_is_error(&self) -> bool {
        self.status_is_error
    }

    /// C# `LastPresentStartedFromRam`.
    pub fn last_present_started_from_ram(&self) -> bool {
        self.last_present_started_from_ram
    }

    /// C# `IsCompareVisible` (`compare.is_visible()`).
    pub fn is_compare_visible(&self) -> bool {
        self.multi_view_visible()
    }

    /// Rust-only (Lightroom plan C2): several photos are on screen (Compare or the survey). The only reader of the
    /// Compare visibility.
    pub fn multi_view_visible(&self) -> bool {
        self.compare.is_visible() || self.survey.is_open()
    }

    /// Rust-only (Lightroom plan C2): the selected photo of the multi-photo view; the only reader of the Compare selection.
    pub fn multi_selected_path(&self) -> Option<&str> {
        self.survey.selected_path().or_else(|| self.compare.selected_path())
    }

    /// C# `CurrentPhotoInfo`.
    pub fn current_photo_info(&self) -> Option<&PhotoInfo> {
        self.current_photo_info.as_ref()
    }

    /// Rust-only (E7): [`Self::current_photo_info`] with the sizes of the look on screen.
    pub fn shown_photo_info(&self) -> Option<PhotoInfo> {
        let info = self.current_photo_info.as_ref()?;
        Some(match &self.shown_look {
            Some(look) => info.reshaped(look),
            None => info.clone(),
        })
    }

    /// C# `DeferNextPreloadKick { get; }`.
    pub fn defer_next_preload_kick(&self) -> bool {
        self.defer_next_preload_kick
    }

    /// C# `DeferNextPreloadKick { set; }` (startup: the launch image's frame first, then preloading).
    pub fn set_defer_next_preload_kick(&mut self, value: bool) {
        self.defer_next_preload_kick = value;
    }

    /// Rust-only (W8): from now on a presented photo does not start the preload around it.
    pub fn hold_preload_kick(&mut self) {
        self.hold_preload_kick = true;
    }

    /// Rust-only: preload kicks are held back until [`ImagePresenter::release_preload_kick`].
    pub fn is_preload_kick_held(&self) -> bool {
        self.hold_preload_kick
    }

    /// Ends the hold and starts the preload that was held back, if its photo is still the one navigated to.
    pub fn release_preload_kick(&mut self, env: &mut PresenterEnv<'_>) {
        self.hold_preload_kick = false;
        if let Some((token, index, previous)) = self.held_kick.take()
            && self.clock.is_navigation_current(token)
        {
            self.kick_preload(env, index, previous.as_deref());
        }
    }

    /// C# `ZoomDetail` (read-only view: `held_original`, `is_showing_original`, `is_raw_decode_indicator_visible`, `pending_load`). Mutations go through the presenter
    /// (`set_viewer_zoom`, `refresh_zoom_detail`, `reset_zoom_detail`) so their effects are applied.
    pub fn zoom_detail(&self) -> &ZoomDetailLoader {
        &self.zoom_detail
    }

    /// Replaces the `OriginalShown` measure hook (C# `ZoomDetail.OriginalShown += ..`).
    pub fn set_original_shown_hook(&mut self, hook: Option<PathHook>) {
        self.original_shown_hook = hook;
    }

    /// Rust-only (E3): connects the edits and the renderer that shows them. Once, before the first present.
    pub fn set_develop(&mut self, source: Arc<dyn EditSource>, renderer: ToneRenderer) {
        self.develop.set_backend(source, renderer);
    }

    /// Rust-only (Basic mode): draws every photo without its edit; the edits stay stored.
    pub fn set_edits_suppressed(&mut self, suppressed: bool) {
        self.develop.set_suppressed(suppressed);
    }

    /// Rust-only: connects the decoder of "develop from sensor data". Without it such a photo keeps its preview.
    pub fn set_raw_sensor(&mut self, backend: RawSensorBackend) {
        self.develop.set_raw_sensor(backend);
    }

    /// Rust-only: connects what reads videos.
    pub fn set_video_sources(&mut self, sources: VideoPresentSources) {
        self.video_sources = Some(sources);
    }

    /// Rust-only: what a present of this folder load read about the video at `path`; never reads a file.
    pub fn video_info(&self, path: &str) -> Option<&VideoInfo> {
        self.video_infos.get(&ignore_case_key(path))
    }

    /// Rust-only: the video navigated to and what is known about it; `None` for a photo and while it is read.
    pub fn current_video(&self) -> Option<(&str, &VideoInfo)> {
        let path = self.current_navigation_path.as_deref()?;
        if !is_video_path(path) {
            return None;
        }
        Some((path, self.video_info(path)?))
    }

    /// Rust-only: connects the lens database. Without it no photo is corrected by it.
    pub fn set_lens_database(&mut self, backend: LensBackend) {
        self.develop.set_lens_database(backend);
    }

    /// Rust-only: what the lens database said about the photos; `None` without it.
    pub(crate) fn lens_answers(&self) -> Option<&Arc<LensAnswers>> {
        self.develop.lens_answers()
    }

    /// Rust-only: renders the photo on screen again when it lacks the lens profile and the photo has been read since.
    pub(crate) fn redo_missed_lens(&mut self) {
        self.develop.redo_missed_lens(&self.clock);
    }

    /// Rust-only: what is to be said about the sensor development of the photo on screen.
    pub fn raw_state(&self) -> Option<RawState> {
        self.develop.raw_state(&self.clock)
    }

    /// Rust-only: the photo on screen is still to show the noise reduction `noise`.
    pub(crate) fn noise_waits(&self, noise: Option<Denoise>) -> bool {
        self.develop.noise_waits(noise, &self.clock)
    }

    /// Rust-only: `None` without a decoder of sensor data connected; inside, why it cannot be used.
    pub(crate) fn raw_unavailable(&self) -> Option<Option<&str>> {
        self.develop.raw_sensor().map(|sensor| sensor.unavailable())
    }

    /// Rust-only: the camera profile `key` when a render has read it.
    pub(crate) fn camera_profile(
        &self,
        key: pr_core::edit::blob_store::BlobKey,
    ) -> Option<std::sync::Arc<pr_core::camera_profile::CameraProfile>> {
        self.develop.camera_profile(key)
    }

    /// Rust-only: what the file of the photo on screen says about its lens profile.
    pub(crate) fn raw_profile(&self) -> ProfileState {
        self.develop.raw_profile(&self.clock)
    }

    /// Rust-only: the developed base of `path` with `values` and the lens profile of the file, when this session made one.
    pub(crate) fn raw_thumbnail(
        &self,
        path: &str,
        values: &BaseValues,
    ) -> Option<(Arc<PixelBuffer>, Option<Arc<LensProfile>>)> {
        self.develop.raw_sensor()?.thumbnail(&ignore_case_key(path), values)
    }

    /// Rust-only: what reads the sensor base of the photo on screen on a worker.
    pub(crate) fn sensor_source(&self) -> Option<crate::coordinators::develop::SensorSource> {
        self.develop.sensor_source(&self.clock)
    }

    /// Rust-only: the camera match a render measured for `path`.
    pub(crate) fn camera_match(&self, path: &str) -> Option<i32> {
        self.develop.camera_match(path)
    }

    /// Rust-only: see `DevelopLoader::retry_noise`.
    pub(crate) fn retry_noise(&mut self, path: &str, base: pr_core::edit::blob_store::BlobKey) -> bool {
        self.develop.retry_noise(path, base)
    }

    /// Rust-only: see `DevelopLoader::drop_renders`.
    pub(crate) fn drop_renders(&mut self, path: &str) {
        self.develop.drop_renders(path);
    }

    /// Rust-only: frees the sensor data; an export decodes its own.
    pub(crate) fn release_raw_sensor(&self) {
        self.develop.release_sensor();
    }

    /// Rust-only: low-resource mode keeps the sensor data reduced.
    pub(crate) fn set_raw_low_resource(&mut self, on: bool) {
        self.develop.set_low_resource(on);
    }

    /// Rust-only (Develop): the analysis planes kept for the photo on screen.
    pub fn develop_planes(&self) -> Arc<PlaneCache> {
        self.develop.planes()
    }

    /// Rust-only (E4): edit mode set the look of the photo at `path`; shows what is at hand and renders the rest.
    pub fn edit_preview(&mut self, path: &str, look: EditLook) -> PresenterChanges {
        if !self.multi_view_visible()
            && let Some(developed) = self.develop.adjust(path, look, &self.clock)
        {
            self.apply_developed(developed);
        }
        self.sync_crop_detail();
        self.take_changes()
    }

    /// Rust-only (Develop D11): a slider or the crop frame is held, or was let go. See `DevelopLoader::set_dragging`.
    pub fn set_edit_dragging(&mut self, dragging: bool) {
        self.develop.set_dragging(dragging, &self.clock);
    }

    /// Rust-only (E4): edit mode read the stored look of `path`; shows it when the screen does not.
    pub fn edit_opened(&mut self, path: &str, look: EditLook) -> PresenterChanges {
        if !self.multi_view_visible()
            && let Some(developed) = self.develop.show_stored(path, look, &self.clock)
            && !self
                .current_image()
                .is_some_and(|shown| same_platform_image(shown, &developed.image))
        {
            self.apply_developed(developed);
        }
        self.sync_crop_detail();
        self.take_changes()
    }

    /// Rust-only (multi-select): one write stored these looks; shows the one of the photo on screen.
    pub fn edits_stored(&mut self, looks: &[(String, EditLook)]) -> PresenterChanges {
        if let Some(developed) = self.develop.stored_many(looks, &self.clock)
            && !self.multi_view_visible()
        {
            self.apply_developed(developed);
        }
        self.take_changes()
    }

    /// Rust-only (B2): a merged backup added edits to the store.
    pub fn stored_edits_added(&mut self) {
        self.develop.stored_edits_added();
    }

    /// Rust-only (W10): shows the photo on screen with `look` instead of its own, or (`None`) with its own again. Only the
    /// screen: `window_look`, the save and the export do not see it. A change of the photo drops it.
    pub fn set_display_look(&mut self, look: Option<EditLook>) -> PresenterChanges {
        if let Some(developed) = self.develop.set_display_look(look, &self.clock)
            && !self.multi_view_visible()
            && !(self.current_original_width == developed.width
                && self.current_original_height == developed.height
                && self
                    .current_image()
                    .is_some_and(|shown| same_platform_image(shown, &developed.image)))
        {
            self.apply_developed(developed);
        }
        self.take_changes()
    }

    /// Rust-only (W10): the display look that is set.
    pub fn display_look(&self) -> Option<EditLook> {
        self.develop.display_look()
    }

    /// Rust-only (W15): the size of the upright photo on screen, before its look.
    pub fn uncropped_size(&self) -> Option<(i32, i32)> {
        self.develop.uncropped_size(&self.clock)
    }

    /// Rust-only (Develop): the photo on screen before its look, for a job that reads its pixels; never reads a file.
    pub fn unedited_image(&self) -> Option<PlatformImage> {
        self.develop.unedited_image(&self.clock)
    }

    /// Rust-only (E4): the look stopped changing; a full-resolution image on screen is edited too.
    pub fn edit_settled(&mut self) {
        self.develop.settle_full(&self.clock);
    }

    /// Rust-only (E4): the look this window read or set for the photo at `path`.
    pub(crate) fn window_look(&self, path: &str) -> Option<EditLook> {
        self.develop.window_look(path)
    }

    /// Rust-only (W16): the edit the photo at `path` is known to have; never reads a file.
    pub fn edit_of(&self, path: &str) -> Option<EditLook> {
        self.develop.edit_of(path)
    }

    /// Rust-only (W16): draws an edit into an image. `None` without edits.
    pub(crate) fn edit_renderer(&self) -> Option<ToneRenderer> {
        self.develop.renderer()
    }

    /// Rust-only (E4): the save of the look of `path` ended (`stored` = it succeeded).
    pub fn edit_saved(&mut self, path: &str, stored: bool) {
        self.develop.saved(path, stored);
    }

    /// Rust-only (E3): an edit is being looked up or rendered. Not part of [`Self::is_idle`]: file actions never wait
    /// for it.
    pub fn is_developing(&self) -> bool {
        self.develop.busy()
    }

    /// Rust-only: an edit of the photo on screen is being looked up or rendered.
    pub fn is_developing_current(&self) -> bool {
        self.develop.busy_with_current()
    }

    // ---- commands ----

    /// C# `ClearPresentation()`: `current_navigation_path = None`, `current_photo_info = None`, `info_while_original_shown = None`, `zoom_detail.reset()` (apply effects),
    /// `update_current_image(None, 0, 0, None)`, `compare.clear(ctx)`. Does not touch a present in flight (its token is what guards it).
    pub fn clear_presentation(&mut self, env: &mut PresenterEnv<'_>) -> PresenterChanges {
        self.current_navigation_path = None;
        self.changes |= PresenterChanges::CURRENT_PATH;
        self.current_photo_info = None;
        self.changes |= PresenterChanges::PHOTO_INFO;
        self.info_while_original_shown = None;
        let effects = self.zoom_detail.reset();
        self.apply_zoom_effects(effects);
        self.multi_detail.reset();
        self.end_survey();
        self.develop.leave_photo(); // Rust-only (E3): no photo is on screen
        self.update_current_image(None, 0, 0, None);
        if !self.compare.clear(&env.format).is_empty() {
            self.changes |= PresenterChanges::COMPARE;
        }
        self.take_changes()
    }

    /// C# `EvictCachedPath(path)`: `preview_service.evict_cached_path(path, Some(&|normalized| preload.remove_preloaded_keys_for_path(normalized)))`. Per path: never clears the
    /// whole cache. The error of the service (invalid / too long path) is returned.
    pub fn evict_cached_path(&self, path: &str) -> Result<(), PreviewError> {
        let preload = &self.preload;
        self.preview_service.evict_cached_path(
            path,
            Some(&|normalized: &str| preload.remove_preloaded_keys_for_path(normalized)),
        )
    }

    /// Rust-only (R7b): the next presentations of the catalog item at `index` keep the selected Compare cell.
    pub fn keep_compare_selection(&mut self, index: i32) {
        self.keep_selection_at = Some(index);
    }

    /// Rust-only (R7b): a write of the photo file at `path` is on its way.
    pub fn note_rewriting(&mut self, path: &str) {
        self.rewriting.insert(ignore_case_key(path));
    }

    /// Rust-only (R7b): true when this folder load rewrites the photo file at `path`.
    pub(super) fn is_rewriting(&self, path: &str) -> bool {
        self.rewriting.contains(&ignore_case_key(path))
    }

    /// Rust-only (R7b): the file at `path` got a new stat but kept its pixels: previews, preload marks and the zoom
    /// detail move to the new stat. Returns the changes of the presenter.
    ///
    /// # Errors
    /// As [`Self::evict_cached_path`].
    pub fn restat_cached_path(
        &mut self,
        path: &str,
        before: FileStat,
        after: FileStat,
    ) -> Result<PresenterChanges, PreviewError> {
        let preload = &self.preload;
        self.preview_service.restat_cached_path(
            path,
            before,
            after,
            Some(&|normalized: &str| preload.remove_preloaded_keys_for_path(normalized)),
        )?;
        self.multi_detail.restat(path);
        let effects = self.zoom_detail.restat(path, before, after);
        self.apply_zoom_effects(effects);
        Ok(self.take_changes())
    }

    /// C# `ResetFileIdentity()`: `presented_file_path = None` (called once when a folder starts loading, so its first image never fades).
    pub fn reset_file_identity(&mut self) {
        self.presented_file_path = None;
        self.rewriting.clear();
        self.survey_reloads.clear();
        self.video_infos.clear();
        self.develop.reset(); // Rust-only (E3): the edits are read again for the new folder
    }

    // ---- the pump ----

    /// Applies every completion that arrived since the last call, on the UI thread: first the zoom-detail loader's (decode done, indicator delay elapsed), then the
    /// presenter's, in arrival order, repeating until both inboxes are empty (a handler may itself queue an event, e.g. through an inline UI scheduler). This is the only
    /// place where the continuations of `PresentCoreAsync` / `RemoveMissingCatalogItemAsync` run. Returns the accumulated changes.
    pub fn pump(&mut self, env: &mut PresenterEnv<'_>) -> PresenterChanges {
        loop {
            let zoom_pending = self.zoom_detail.queued_events() > 0;
            let events = self.inbox.drain();
            let details_done = self.multi_detail.pump();
            let develop_pending = self.develop.queued_events() > 0;
            if !zoom_pending && events.is_empty() && !details_done && !develop_pending {
                break;
            }
            let effects = self.zoom_detail.pump();
            self.apply_zoom_effects(effects);
            if let Some(developed) = self.develop.pump(&self.clock) {
                self.apply_developed(developed);
            }
            for event in events {
                self.dispatch(env, event);
            }
            if details_done {
                self.update_multi_detail(env);
            }
        }
        self.take_changes()
    }

    /// True when no present, no missing-run and no worker completion is outstanding (nothing left for `pump` to resume).
    pub fn is_idle(&self) -> bool {
        self.navigation.is_none()
            && self.missing.is_none()
            && self.inbox.is_empty()
            && !self.zoom_detail.pending_load()
            && self.zoom_detail.queued_events() == 0
            && !self.multi_detail.pending_load()
            && self.survey_load.as_ref().is_none_or(|load| load.in_flight.is_none())
    }

    /// Hang guard for tests: blocks until a worker completion is queued (presenter or zoom loader) or `timeout` elapsed. Never called by production code.
    pub fn wait_for_event(&self, timeout: std::time::Duration) -> bool {
        // The two inboxes have separate condition variables: poll them in short slices so either one ends the wait.
        const SLICE: std::time::Duration = std::time::Duration::from_millis(2);
        let deadline = Instant::now() + timeout;
        loop {
            if !self.inbox.is_empty()
                || self.zoom_detail.queued_events() > 0
                || self.multi_detail.queued_events() > 0
                || self.develop.queued_events() > 0
            {
                return true;
            }
            if self.inbox.wait_ready(SLICE)
                || self.zoom_detail.wait_for_event(SLICE)
                || self.multi_detail.wait_for_event(SLICE)
                || self.develop.wait_for_event(SLICE)
            {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
        }
    }

    // ---- private helpers shared with the other files ----

    /// Routes one event to its continuation.
    pub(super) fn dispatch(&mut self, env: &mut PresenterEnv<'_>, event: PresenterEvent) {
        let token = event.token();
        self.observe_retired_event(&event);
        match event {
            PresenterEvent::Stat { token, purpose, result } => match purpose {
                StatPurpose::Initial => self.on_initial_stat(env, token, result),
                StatPurpose::Refresh => self.on_refresh_stat(env, token, result),
                StatPurpose::Recheck => self.on_recheck_stat(env, token, result),
                StatPurpose::NextForMissing => self.on_missing_next_stat(env, token, result),
            },
            PresenterEvent::StatAbandoned {
                token,
                purpose,
                panicked,
            } => {
                if panicked {
                    crate::misc::app_log::AppLog::global().error(
                        &format!("ShowImage stat worker panicked token={token} purpose={purpose:?}"),
                        None,
                    );
                }
                match purpose {
                    StatPurpose::Initial => {
                        self.take_navigation(token, |phase| matches!(phase, Phase::AwaitInitialStat));
                    }
                    StatPurpose::Refresh => {
                        self.take_navigation(token, |phase| matches!(phase, Phase::AwaitRefreshStat));
                    }
                    StatPurpose::Recheck => {
                        self.take_navigation(token, |phase| matches!(phase, Phase::AwaitRecheckStat));
                    }
                    StatPurpose::NextForMissing => {
                        if self
                            .missing
                            .as_ref()
                            .is_some_and(|run| run.token == token && run.pending_next.is_some())
                        {
                            self.missing = None;
                        }
                    }
                }
            }
            PresenterEvent::Thumbnail { token, result } => self.on_thumbnail(env, token, result),
            PresenterEvent::Preview { token, result } => self.on_preview(env, token, result),
            PresenterEvent::FrameYielded { token, purpose } => match purpose {
                YieldPurpose::DeferredKick { index } => self.on_deferred_kick_due(env, token, index),
                YieldPurpose::PostFrame => self.on_post_frame_yield(env, token),
            },
            PresenterEvent::Dimensions { token, result } => self.on_dimensions(env, token, result),
            PresenterEvent::ComparePreview { token, side, result } => self.on_compare_preview(env, token, side, result),
            PresenterEvent::CompareSizes { token, left, right } => self.on_compare_sizes(env, token, left, right),
            PresenterEvent::CompareHash { token, side, result } => self.on_compare_hash(env, token, side, result),
            PresenterEvent::SurveyPreview { token, path, result } => self.on_survey_preview(env, token, path, result),
            PresenterEvent::Video { token, outcome } => self.on_video(env, token, outcome),
        }
        if !self.has_wait_for(token) {
            self.retire_child_waiters(token);
        }
    }

    pub(super) fn has_wait_for(&self, token: i64) -> bool {
        self.navigation.as_ref().is_some_and(|nav| nav.token == token)
            || self
                .missing
                .as_ref()
                .is_some_and(|run| run.token == token && run.pending_next.is_some())
            || self.retired_waits.contains_key(&token)
    }

    pub(super) fn retire_child_waiters(&mut self, child: i64) {
        retire_wait_chain(&mut self.retired_waits, &mut self.retired_parent_by_child, child);
    }

    pub(super) fn track_child_present(&mut self, parent: i64, child: i64) {
        self.retired_parent_by_child.insert(child, parent);
    }

    fn observe_retired_event(&mut self, event: &PresenterEvent) {
        let token = event.token();
        let Some(wait) = self.retired_waits.get_mut(&token) else {
            return;
        };
        let complete = wait.observes(event);
        if complete {
            self.retired_waits.remove(&token);
        }
    }

    pub(super) fn track_superseded_navigation(&mut self) {
        let Some(nav) = self.navigation.take() else {
            return;
        };
        let wait = match nav.phase {
            Phase::AwaitInitialStat => Some(RetiredWait::Stat(StatPurpose::Initial)),
            Phase::AwaitPreview {
                race: ThumbnailRace::Pending,
            } => Some(RetiredWait::ThumbnailOrPreview),
            Phase::AwaitPreview {
                race: ThumbnailRace::Shown | ThumbnailRace::Abandoned | ThumbnailRace::NotStarted,
            } => Some(RetiredWait::Preview),
            Phase::AwaitFrameYield => Some(RetiredWait::FrameYield),
            Phase::AwaitDimensions => Some(RetiredWait::Dimensions),
            Phase::AwaitRefreshStat => Some(RetiredWait::Stat(StatPurpose::Refresh)),
            Phase::AwaitRecheckStat => Some(RetiredWait::Stat(StatPurpose::Recheck)),
            Phase::AwaitVideo => Some(RetiredWait::Video),
            Phase::AwaitCompare(progress) => Some(match progress.stage {
                CompareStage::Previews { left, right } => RetiredWait::ComparePreviews {
                    left: left.is_none(),
                    right: right.is_none(),
                },
                CompareStage::Sizes => RetiredWait::CompareSizes,
                CompareStage::Hashes { left, right } => RetiredWait::CompareHashes {
                    left: left.is_none(),
                    right: right.is_none(),
                },
            }),
        };
        if let Some(wait) = wait {
            self.retired_waits.insert(nav.token, wait);
        }
    }

    /// Returns and clears the accumulated changes.
    pub(super) fn take_changes(&mut self) -> PresenterChanges {
        std::mem::take(&mut self.changes)
    }

    /// C# `UpdateCurrentImage(image, originalWidth, originalHeight, path)` (lines 800 to 818). Order: dimensions (0 when `image` is `None`), `current_image`, the file-change decision,
    /// `presented_file_path` (None when `image` is `None`, else `path` when given: a same-source swap passes no path and keeps the identity), `sink.set_current_image`, then the zoom sync. Marks `CURRENT_IMAGE`.
    /// Rust-only (E3): the image of an edited photo is replaced by its edited one, or held back while the previous edited one stays.
    /// A cropped one comes with the cropped size (E7), so the viewer and 100 % zoom never see the uncropped one.
    pub(super) fn update_current_image(
        &mut self,
        image: Option<PlatformImage>,
        original_width: i32,
        original_height: i32,
        path: Option<&str>,
    ) {
        let photo = path.or(self.presented_file_path.as_deref());
        let shown = match (&image, photo) {
            (Some(base), Some(photo)) if self.develop.is_connected() && !self.multi_view_visible() => {
                let full = self
                    .zoom_detail
                    .held_original()
                    .is_some_and(|held| same_platform_image(held.platform_image(), base));
                self.develop.present(
                    photo,
                    base,
                    full,
                    self.is_same_source_swap,
                    self.clock.current_navigation(),
                    original_width,
                    original_height,
                )
            }
            _ => {
                self.develop.clear_current();
                Shown::Base
            }
        };
        match shown {
            Shown::Base => self.assign_image(image, original_width, original_height, path, None),
            Shown::Edited(edited) => {
                self.assign_image(Some(edited.image), edited.width, edited.height, path, edited.look);
            }
            Shown::Hold => {}
        }
    }

    /// Rust-only (E3): puts the edited image that is now ready in place of the one on screen (same photo).
    fn apply_developed(&mut self, developed: Developed) {
        self.is_same_source_swap = true;
        self.assign_image(
            Some(developed.image),
            developed.width,
            developed.height,
            None,
            developed.look,
        );
        self.is_same_source_swap = false;
    }

    /// The assignment of [`Self::update_current_image`], with the image exactly as given. `original_*` belong to it:
    /// those of `look` when it is set.
    pub(super) fn assign_image(
        &mut self,
        image: Option<PlatformImage>,
        original_width: i32,
        original_height: i32,
        path: Option<&str>,
        look: Option<EditLook>,
    ) {
        // Dimensions first: the sink's image-changed callback reads them to size the element.
        let has_image = image.is_some();
        let turns_of = |look: &Option<EditLook>| look.as_ref().map_or(0, |look| look.geometry.turns);
        let turned = turns_of(&look) - turns_of(&self.shown_look);
        self.shown_look = if has_image { look } else { None };
        self.current_original_width = if has_image { original_width } else { 0 };
        self.current_original_height = if has_image { original_height } else { 0 };
        self.current_image.clone_from(&image);
        let is_file_change = ImageTransitionDecision::should_transition(
            self.presented_file_path.as_deref(),
            if has_image { path } else { None },
            self.multi_view_visible(),
        );
        // A same-source swap (no path) keeps the file identity; only clearing the image forgets it.
        if !has_image {
            self.presented_file_path = None;
        } else if let Some(path) = path {
            self.presented_file_path = Some(path.to_owned());
        }
        self.changes |= PresenterChanges::CURRENT_IMAGE;
        let change = ImageChange {
            presented_path: self.current_navigation_path.as_deref(),
            original_width: self.current_original_width,
            original_height: self.current_original_height,
            is_same_source_swap: self.is_same_source_swap,
            quarter_turns: if self.is_same_source_swap {
                turned.rem_euclid(4)
            } else {
                0
            },
        };
        self.sink.set_current_image(image, is_file_change, &change);
        self.sync_viewer_zoom_from_sink();
        self.sync_crop_detail();
    }

    /// C# `UpdateStatus(status, needsAttention)`: stores both, then `sink.set_status_text(status)`. Marks `STATUS`.
    pub(super) fn update_status(&mut self, status: String, needs_attention: bool) {
        self.status_text = status;
        self.status_needs_attention = needs_attention;
        self.status_is_error = false;
        self.changes |= PresenterChanges::STATUS;
        self.sink.set_status_text(&self.status_text);
    }

    /// [`Self::update_status`] with attention for an image error (`status::image_error`), flagged so the overlay can tint it.
    pub(super) fn update_error_status(&mut self, status: String) {
        self.update_status(status, true);
        self.status_is_error = true;
    }
}

#[cfg(test)]
mod retired_wait_tests {
    use super::*;

    fn abandoned(purpose: StatPurpose) -> PresenterEvent {
        PresenterEvent::StatAbandoned {
            token: 1,
            purpose,
            panicked: false,
        }
    }

    #[test]
    fn retired_preview_any_and_shown_waits_observe_the_correct_race_completion() {
        let mut pending = RetiredWait::ThumbnailOrPreview;
        assert!(!pending.observes(&abandoned(StatPurpose::Refresh)));
        assert!(!pending.observes(&PresenterEvent::FrameYielded {
            token: 1,
            purpose: YieldPurpose::DeferredKick { index: 2 }
        }));
        assert!(pending.observes(&PresenterEvent::Thumbnail {
            token: 1,
            result: Ok(None)
        }));

        let mut shown = RetiredWait::Preview;
        assert!(!shown.observes(&PresenterEvent::Thumbnail {
            token: 1,
            result: Ok(None)
        }));
        assert!(shown.observes(&PresenterEvent::Preview {
            token: 1,
            result: Err(PreviewError::Canceled)
        }));
    }

    #[test]
    fn retired_compare_waits_for_both_preview_and_hash_results() {
        let mut previews = RetiredWait::ComparePreviews {
            left: true,
            right: true,
        };
        assert!(!previews.observes(&PresenterEvent::ComparePreview {
            token: 1,
            side: CompareSide::Left,
            result: Err(PreviewError::Canceled)
        }));
        assert!(previews.observes(&PresenterEvent::ComparePreview {
            token: 1,
            side: CompareSide::Right,
            result: Err(PreviewError::Canceled)
        }));

        let mut hashes = RetiredWait::CompareHashes {
            left: true,
            right: true,
        };
        assert!(!hashes.observes(&PresenterEvent::CompareHash {
            token: 1,
            side: CompareSide::Right,
            result: Err(FileHashError::Canceled)
        }));
        assert!(hashes.observes(&PresenterEvent::CompareHash {
            token: 1,
            side: CompareSide::Left,
            result: Err(FileHashError::Canceled)
        }));
        let mut sizes = RetiredWait::CompareSizes;
        assert!(sizes.observes(&PresenterEvent::CompareSizes {
            token: 1,
            left: None,
            right: None
        }));
    }

    #[test]
    fn retired_stat_and_frame_waits_require_the_exact_purpose() {
        let mut stat_wait = RetiredWait::Stat(StatPurpose::Initial);
        assert!(!stat_wait.observes(&abandoned(StatPurpose::NextForMissing)));
        assert!(stat_wait.observes(&abandoned(StatPurpose::Initial)));
        let mut frame = RetiredWait::FrameYield;
        assert!(!frame.observes(&PresenterEvent::FrameYielded {
            token: 1,
            purpose: YieldPurpose::DeferredKick { index: 0 }
        }));
        assert!(frame.observes(&PresenterEvent::FrameYielded {
            token: 1,
            purpose: YieldPurpose::PostFrame
        }));
    }

    #[test]
    fn retired_dimensions_wait_observes_only_matching_success_or_error_completion() {
        let unrelated = [
            abandoned(StatPurpose::Initial),
            PresenterEvent::FrameYielded {
                token: 1,
                purpose: YieldPurpose::PostFrame,
            },
            PresenterEvent::Preview {
                token: 1,
                result: Err(PreviewError::Canceled),
            },
        ];
        let mut successful_wait = RetiredWait::Dimensions;
        for event in &unrelated {
            assert!(!successful_wait.observes(event));
        }
        assert!(successful_wait.observes(&PresenterEvent::Dimensions {
            token: 1,
            result: Ok(Some((400, 300))),
        }));

        let mut failed_wait = RetiredWait::Dimensions;
        for event in &unrelated {
            assert!(!failed_wait.observes(event));
        }
        assert!(failed_wait.observes(&PresenterEvent::Dimensions {
            token: 1,
            result: Err(PreviewError::Canceled),
        }));
    }

    #[test]
    fn retired_child_parent_chain_cleanup_is_iterative() {
        let mut waits = std::collections::HashMap::new();
        let mut parents = std::collections::HashMap::new();
        for parent in 1..20_001_i64 {
            parents.insert(parent + 1, parent);
            waits.insert(parent, RetiredWait::Preview);
        }
        retire_wait_chain(&mut waits, &mut parents, 20_001);
        assert!(waits.is_empty());
        assert!(parents.is_empty());
    }
}
