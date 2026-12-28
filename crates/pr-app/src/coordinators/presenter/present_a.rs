//! Port of `PhotoReview.App.Shared/Coordinators/ImagePresenter.cs` lines 222 to 511: `PresentAsync` and steps 1 to 5 of `PresentCoreAsync`; the INV-1 choke point.
//! One `Navigation` record per present is resumed from `ImagePresenter::pump` when a worker completion arrives.
//! INV-1 / INV-9: every continuation finds ITS record (token and phase), then asks the clock whether the token is still current before it touches the sink, the catalog or a cache.

use std::sync::Arc;
use std::time::{Duration, Instant};

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::{CatalogEntry, is_video_path};
use pr_core::diagnostics::perf::{self, PhotoReviewPerf};
use pr_core::model::LoadingMode;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{PathError, get_file_name};
use pr_core::text::ignore_case_key;
use pr_imaging::cache::thumbnails::{ThumbnailError, ThumbnailResult};
use pr_imaging::cache_key::CacheKeyError;
use pr_imaging::decode_types::{DecodeBox, PlatformImage};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::service::{PreviewImage, PreviewResult};
use pr_l10n::template::describe;

use crate::coordinators::zoom_detail::{CompletionInbox, catch_job};
use crate::misc::app_log::AppLog;
use crate::video::{VideoFrame, VideoInfo};
use crate::viewmodels::format::status;

use super::compare_pair::BusyRetryDelay;
use super::photo_info::{PhotoInfo, StatOutcome, StatResult, stat_now};
use super::present_b::PresentFailure;
use super::state::ImagePresenter;
use super::state::{
    EntryMetadata, Navigation, Phase, PresentError, PresentRequest, PresentSettings, PresenterChanges, PresenterEnv,
    PresenterEvent, StatPurpose, ThumbnailRace, VideoOutcome, VideoPresentSources, YieldPurpose,
};

/// Thread name of the job that waits for the viewer preview.
const PREVIEW_WAIT_THREAD: &str = "PhotoReviewRs.PresentPreviewWait";
/// Thread name of the job that waits for the thumbnail.
const THUMBNAIL_WAIT_THREAD: &str = "PhotoReviewRs.PresentThumbnailWait";
/// Thread name of the job that reads the info and poster of a video.
pub(super) const VIDEO_THREAD: &str = "PhotoReviewRs.PresentVideo";
/// The longest side of a poster.
const MAX_POSTER_SIDE: u32 = 1280;

/// `Stopwatch.ElapsedMilliseconds` of an [`Instant`].
fn elapsed_ms(since: Instant) -> i64 {
    i64::try_from(since.elapsed().as_millis()).unwrap_or(i64::MAX)
}

/// Width and height of a frame as it is shown.
fn shown_video_size(info: &VideoInfo) -> (i32, i32) {
    let width = i32::try_from(info.width).unwrap_or(0);
    let height = i32::try_from(info.height).unwrap_or(0);
    if info.rotation == 90 || info.rotation == 270 {
        (height, width)
    } else {
        (width, height)
    }
}

/// `frame` as a picture of the viewer; `None` when it is not `width * height` pixels or memory is short.
fn poster_of(frame: &VideoFrame) -> Option<(PlatformImage, i32, i32)> {
    let width = i32::try_from(frame.width).ok()?;
    let height = i32::try_from(frame.height).ok()?;
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).ok()?;
    let stride = usize::try_from(buffer.stride()).ok()?;
    let rows = usize::try_from(height).ok()?;
    if frame.pixels.len() < stride.checked_mul(rows)? {
        return None;
    }
    for (y, row) in (0..height).zip(frame.pixels.chunks_exact(stride)) {
        buffer.get_row_mut(y).ok()?.copy_from_slice(row);
    }
    Some((PlatformImage::Pixels(Arc::new(buffer)), width, height))
}

/// A plain dark picture in the shape of the video (16:9 when it is not known), for one without a thumbnail.
fn placeholder_of(info: Option<&VideoInfo>, max_side: u32) -> Option<(PlatformImage, i32, i32)> {
    let side = i32::try_from(max_side).ok()?;
    let (width, height) = info
        .map(shown_video_size)
        .filter(|&(width, height)| width > 0 && height > 0)
        .unwrap_or((1920, 1080));
    let (width, height) = DecodeBox::new(side, side).fit(width, height);
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).ok()?;
    for y in 0..height {
        for pixel in buffer.get_row_mut(y).ok()?.chunks_exact_mut(4) {
            pixel.copy_from_slice(&[32, 32, 32, 255]);
        }
    }
    Some((PlatformImage::Pixels(Arc::new(buffer)), width, height))
}

/// The worker part of a video present. The video file is never opened by the image decoders.
fn read_video(
    sources: &VideoPresentSources,
    file_system: &dyn FileSystem,
    path: &str,
    max_side: u32,
    cancel: &CancelToken,
) -> VideoOutcome {
    let mut outcome = VideoOutcome::default();
    if cancel.is_canceled() {
        return outcome;
    }
    outcome.info = sources.info.info(path).ok();
    if cancel.is_canceled() {
        return outcome;
    }
    outcome.picture = sources
        .thumbnails
        .thumbnail(path, max_side)
        .ok()
        .and_then(|frame| poster_of(&frame));
    if outcome.picture.is_none() {
        outcome.missing = outcome.info.is_none() && stat_now(file_system, path).outcome == StatOutcome::Missing;
        outcome.picture = placeholder_of(outcome.info.as_ref(), max_side);
    }
    outcome
}

/// Sends the `Video` event of `token` when it is dropped, so a request replaced before it ran is answered too.
struct VideoReply {
    inbox: CompletionInbox<PresenterEvent>,
    token: i64,
    outcome: VideoOutcome,
}

impl Drop for VideoReply {
    fn drop(&mut self) {
        let outcome = std::mem::take(&mut self.outcome);
        self.inbox.send(PresenterEvent::Video {
            token: self.token,
            outcome,
        });
    }
}

/// One video for the video job: one is read at a time and only the latest one waits, as for a held key.
pub(super) struct VideoRequest {
    reply: VideoReply,
    sources: VideoPresentSources,
    file_system: Arc<dyn FileSystem>,
    path: String,
    max_side: u32,
    delay: Duration,
    wait: BusyRetryDelay,
    /// Of the navigation that asked.
    cancel: CancelToken,
}

pub(super) fn run_video_request(request: VideoRequest, _ticket: u64, _cancel: &CancelToken) {
    let VideoRequest {
        mut reply,
        sources,
        file_system,
        path,
        max_side,
        delay,
        wait,
        cancel,
    } = request;
    if !delay.is_zero() {
        wait(delay, &cancel);
    }
    reply.outcome = read_video(&sources, file_system.as_ref(), &path, max_side, &cancel);
}

/// The catalog size as the `int` the status formatters take.
pub(super) fn catalog_count(env: &PresenterEnv<'_>) -> i32 {
    i32::try_from(env.catalog.count()).unwrap_or(i32::MAX)
}

/// Whether a thumbnail failure is the C# `OperationCanceledException` (a cancelled token or a cancelled decode).
pub(super) fn thumbnail_error_is_canceled(error: &ThumbnailError) -> bool {
    match error {
        ThumbnailError::Canceled => true,
        ThumbnailError::Decode(decode) => matches!(decode.kind(), DecodeError::Canceled),
        _ => false,
    }
}

impl ImagePresenter {
    /// C# `PresentAsync(index, allowCompare, pathOverride, includeCaptureGroupInCompare)`. Returns once the first step is posted: the stat is on the stat worker, the rest happens in `pump`.
    /// `Err(PresentError::PathNotInEntry)` is the synchronous C# `ArgumentException` (checked BEFORE any state change, after the index range check).
    /// An out-of-range index is `Ok` with no change at all (no token taken, no sink call, `LastPresentStartedFromRam` untouched).
    pub fn present(
        &mut self,
        env: &mut PresenterEnv<'_>,
        request: PresentRequest,
    ) -> Result<PresenterChanges, PresentError> {
        self.begin_present(env, request, 0, None)?;
        Ok(self.take_changes())
    }

    /// The navigation record of `token` when it waits at a phase `accepts`; `None` for an event of a superseded present (the newer one replaced the
    /// record) or an event that does not belong to the phase the record is at. The record stays in place when it is not taken.
    pub(super) fn take_navigation(&mut self, token: i64, accepts: impl FnOnce(&Phase) -> bool) -> Option<Navigation> {
        match &self.navigation {
            Some(nav) if nav.token == token && accepts(&nav.phase) => self.navigation.take(),
            _ => None,
        }
    }

    /// `PresentCoreAsync` up to the first `await` (lines 234 to 296). The C# order is pinned by tests: range and `path_override` check, token + `set_current`,
    /// a NEW viewer `CancelToken` (the previous one is cancelled, INV-1), zoom reset + preload notify, perf marks, compare / photo-info reset,
    /// then the stat job with the viewer token as its cancellation token (`Phase::AwaitInitialStat`).
    pub(super) fn begin_present(
        &mut self,
        env: &mut PresenterEnv<'_>,
        request: PresentRequest,
        stale_not_found_retries: u8,
        original_previous_navigation_path: Option<String>,
    ) -> Result<(), PresentError> {
        let index = request.index;
        let Some(slot) = usize::try_from(index).ok().filter(|slot| *slot < env.catalog.count()) else {
            return Ok(());
        };
        if let Some(path_override) = request.path_override.as_deref() {
            if env.catalog.index_of(path_override) != index {
                return Err(PresentError::PathNotInEntry);
            }
        }
        self.track_superseded_navigation();
        self.last_present_started_from_ram = false;

        let perf_log = PhotoReviewPerf::log();
        let perf = perf_log.is_enabled();
        let started = Instant::now();

        let token = self.clock.next_navigation();
        env.catalog.set_current(index);
        let path = match request.path_override.as_deref() {
            Some(path_override) => path_override.to_owned(),
            None => env.catalog.path_at(slot).to_owned(),
        };
        let previous_navigation_path = if stale_not_found_retries > 0 {
            original_previous_navigation_path
        } else {
            self.current_navigation_path.clone()
        };
        self.current_navigation_path = Some(path.clone());
        self.changes |= PresenterChanges::CURRENT_PATH;

        // perf(preload): this navigation supersedes the previous one -- drop its viewer decode if it has not started yet (a started one finishes and stays cached).
        let viewer_cancel = CancelToken::new();
        if let Some(superseded) = self.viewer_decode_cancel.replace(viewer_cancel.clone()) {
            superseded.cancel();
        }
        // feat(zoom): drop the previous image's zoom-detail decode and release its original now.
        let effects = self.zoom_detail.reset();
        self.apply_zoom_effects(effects);
        self.multi_detail.reset(); // and the Compare originals of the previous pair
        self.end_survey(); // Rust-only (C6): whatever is presented replaces the survey
        self.develop.on_navigation(&path); // Rust-only (E3): and the edits of the previous photo
        self.shown_look = None; // Rust-only (E7): the info of this photo must not be reshaped by it
        self.preload.notify_navigation(index);
        // A held key passes photos faster than a full decode ends: it waits as long as the viewer preview does.
        self.zoom_detail.set_burst_delay(self.preload.get_viewer_decode_delay());

        let perf_path_id = if perf { perf::path_id(&path) } else { String::new() };
        if perf {
            PhotoReviewPerf::set_nav_context(token);
            perf_log.show_start(token, index, &format!("{:?}", env.settings.loading_mode_or_default()));
        }

        // Rust-only (R7b): a re-present after a write keeps the selected cell, and keys meanwhile still act on it.
        // Not once Compare was switched off: the hidden cell must not stay the target of the keys.
        if self.keep_selection_at != Some(index) || !request.allow_compare || !self.compare.is_visible() {
            self.keep_selection_at = None;
        }
        if self.keep_selection_at.is_none() && !self.compare.select(None).is_empty() {
            self.changes |= PresenterChanges::COMPARE;
        }
        // The stat below is awaited off the UI thread, so this navigation is "in progress" from here on: the photo information line must not keep describing the previous image (it is set again below).
        self.current_photo_info = None;
        self.changes |= PresenterChanges::PHOTO_INFO;
        self.info_while_original_shown = None; // the previous photo's preview info must never be restored onto this one

        let log = AppLog::global();
        if log.enabled() {
            log.info(&format!(
                "ShowImage start index={index} count={} token={token} path={path}",
                env.catalog.count()
            ));
        }

        // 2. The stat runs on the navigation stat worker, never on the UI thread; nothing below looks at a cache before it returns.
        let perf_stat_start = if perf { perf::timestamp() } else { 0 };
        self.submit_stat(token, &path, StatPurpose::Initial, &viewer_cancel);
        self.navigation = Some(Navigation {
            token,
            request,
            path,
            previous_navigation_path,
            stale_not_found_retries,
            viewer_cancel,
            started,
            perf,
            phase: Phase::AwaitInitialStat,
            initial_size: 0,
            initial_entry: None,
            current_key: None,
            settings: None,
            ram_ready: false,
            initial_stat: None,
            image: None,
            original_dimensions: None,
            has_inflight: false,
            perf_path_id,
            perf_stat_start,
            perf_thumb_start: 0,
            perf_assigned: 0,
            perf_compare_start: 0,
            perf_dims_start: 0,
            pending_failure: None,
        });
        Ok(())
    }

    /// The code after the initial `await StatOffUiThreadAsync` (lines 298 to 349). A superseded present is dropped. `Missing`: perf mark, then the missing-item removal.
    /// `Error`: log, clear photo info and image, `compare.clear(ctx)`, error status; the catalog is untouched. `Found`: `continue_after_initial_found`.
    pub(super) fn on_initial_stat(&mut self, env: &mut PresenterEnv<'_>, token: i64, result: StatResult) {
        let Some(nav) = self.take_navigation(token, |phase| matches!(phase, Phase::AwaitInitialStat)) else {
            return;
        };
        if !self.clock.is_navigation_current(token) {
            return;
        }
        let StatResult { outcome, stat, error } = result;
        match (outcome, stat) {
            (StatOutcome::Found, Some(stat)) => self.continue_after_initial_found(env, nav, stat),
            (StatOutcome::Error, _) => {
                if nav.perf {
                    PhotoReviewPerf::log().stat(token, perf::ms(nav.perf_stat_start));
                }
                // An unreadable file (share hiccup, access denied) is not a missing one: keep it in the catalog.
                let error = error.unwrap_or_else(|| std::io::Error::other("the file could not be inspected"));
                AppLog::global().error(
                    &format!(
                        "ShowImage stat failed token={token} index={} path={}",
                        nav.request.index, nav.path
                    ),
                    Some(&error),
                );
                self.current_photo_info = None;
                self.changes |= PresenterChanges::PHOTO_INFO;
                // The status names this file, so the previous photo must not stay visible under it.
                self.update_current_image(None, 0, 0, None);
                // Same for a visible comparison pair: it is not this file, and the catalog stays untouched.
                if !self.compare.clear(&env.format).is_empty() {
                    self.changes |= PresenterChanges::COMPARE;
                }
                let text = status::image_error(get_file_name(&nav.path), &describe(&error), &env.format);
                self.update_error_status(text);
            }
            // `Missing` (and a `Found` without a stat, which the stat job never produces).
            _ => {
                if nav.perf {
                    PhotoReviewPerf::log().stat(token, perf::ms(nav.perf_stat_start));
                }
                self.begin_missing_run(env, &nav.path, token, true);
            }
        }
    }

    /// Lines 328 to 377: refresh the catalog entry from the stat just taken, build the cache key from it (a path override or an entry that left the catalog gets a key from the stat),
    /// RAM lookup (a hit records the preload hit), photo info, status. The settings are snapshotted HERE and kept for the whole present.
    /// Then `begin_preview_race` (miss / in flight) or `present_preview` at once (RAM hit).
    pub(super) fn continue_after_initial_found(
        &mut self,
        env: &mut PresenterEnv<'_>,
        mut nav: Navigation,
        stat: FileStat,
    ) {
        // Rust-only: no cache key, preview, zoom detail, hash or source bytes for a video.
        if is_video_path(&nav.path) {
            self.begin_video(env, nav, stat);
            return;
        }
        let token = nav.token;
        let path = nav.path.clone();
        let length = i64::try_from(stat.length).unwrap_or(i64::MAX);
        let is_override = nav.request.path_override.is_some();

        // The key must describe the file as it is now, not as the folder scan saw it.
        let mut entry = env.catalog.find(&path).cloned();
        if !is_override {
            if let Some(stale) = entry.as_ref().filter(|entry| !entry.matches(&stat)) {
                if stale.length.is_some() && stale.last_write_utc.is_some() {
                    self.develop.forget(&path); // Rust-only (E3): another picture, or another edit of it
                    if let Err(error) = self.evict_cached_path(&path) {
                        AppLog::global().error(
                            &format!("ShowImage evict failed token={token} path={path}"),
                            Some(&error),
                        );
                    }
                }
                env.catalog
                    .update_metadata(&path, length, stat.last_write_utc, None, None);
                entry = env.catalog.find(&path).cloned();
            }
        }
        nav.initial_size = length;
        nav.initial_entry = entry.as_ref().map(|entry| EntryMetadata {
            length: entry.length,
            last_write_utc: entry.last_write_utc,
        });

        // The key comes from the stat just taken (no second stat on the UI thread): an entry that left the catalog meanwhile (and a path override) gets a key built from that stat.
        let key_entry = match entry.filter(|_| !is_override) {
            Some(entry) => entry,
            None => match CatalogEntry::new(path.as_str()) {
                Ok(entry) => entry.with_metadata(length, stat.last_write_utc, None, None),
                Err(_) => {
                    // A catalog path is never blank (the entry validated it): the C# `ArgumentException` takes the generic failure branch.
                    let failure = PresentFailure::CacheKey(CacheKeyError::InvalidPath(PathError::Argument));
                    self.fail(env, nav, failure);
                    return;
                }
            },
        };
        let key = match self.preview_service.get_current_cache_key_for_entry(&key_entry) {
            Ok(key) => key,
            Err(error) => {
                self.fail(env, nav, PresentFailure::CacheKey(error));
                return;
            }
        };
        let perf_log = PhotoReviewPerf::log();
        if nav.perf {
            perf_log.stat(token, perf::ms(nav.perf_stat_start));
        }

        let ram = self.preview_service.try_get_cached_preview(&key);
        let ram_ready = ram.is_some();
        self.last_present_started_from_ram = ram_ready;
        let has_inflight = !ram_ready && self.preview_service.has_inflight_preview(&key);
        if nav.perf {
            let result = if ram_ready {
                "ramHit"
            } else if has_inflight {
                "inflight"
            } else {
                "miss"
            };
            perf_log.lookup(token, &nav.perf_path_id, result);
        }
        if ram_ready && self.preload.try_consume_preloaded_key(&key) {
            self.metrics.record_preload_hit();
        }

        // Photo information line: never show the previous image's EXIF; a RAM hit already has this image's.
        self.current_photo_info = ram.as_ref().map(|image| PhotoInfo::from_image(&path, image.as_ref()));
        self.changes |= PresenterChanges::PHOTO_INFO;

        let settings = PresentSettings {
            loading_mode: env.settings.loading_mode_or_default(),
            compare_size_enabled: env.settings.compare_size_enabled,
            compare_hash_enabled: env.settings.compare_hash_enabled,
            keep_zoom: env.settings.keep_zoom_across_images,
        };
        let index = nav.request.index;
        let count = catalog_count(env);
        let initial_status = if ram_ready {
            status::ready(index, count, length, get_file_name(&path), &env.format)
        } else {
            status::loading(index, count, length, &env.format)
        };
        self.update_status(initial_status, !ram_ready);

        let log = AppLog::global();
        if log.enabled() {
            log.info(&format!(
                "ShowImage cache-state token={token} path={path} ramReady={ram_ready} cacheBytes={}",
                self.preview_service.cache_bytes()
            ));
        }

        nav.current_key = Some(key);
        nav.settings = Some(settings);
        nav.ram_ready = ram_ready;
        nav.has_inflight = has_inflight;
        nav.initial_stat = Some(stat);
        match ram {
            Some(image) => self.present_preview(env, nav, image),
            None => self.begin_preview_race(env, nav, stat),
        }
    }

    /// Rust-only: the Found stat of a video. A worker reads its info and poster; like a viewer decode it first waits
    /// out a held key, and does nothing once a newer navigation superseded it.
    fn begin_video(&mut self, env: &mut PresenterEnv<'_>, mut nav: Navigation, stat: FileStat) {
        let token = nav.token;
        let length = i64::try_from(stat.length).unwrap_or(i64::MAX);
        if env.catalog.find(&nav.path).is_some_and(|entry| !entry.matches(&stat)) {
            env.catalog
                .update_metadata(&nav.path, length, stat.last_write_utc, None, None);
        }
        nav.initial_size = length;
        let text = status::loading(nav.request.index, catalog_count(env), length, &env.format);
        self.update_status(text, true);
        nav.phase = Phase::AwaitVideo;

        let Some(sources) = self.video_sources.clone() else {
            let outcome = VideoOutcome {
                info: None,
                picture: placeholder_of(None, MAX_POSTER_SIDE),
                missing: false,
            };
            self.navigation = Some(nav);
            self.on_video(env, token, outcome);
            return;
        };
        let max_side = match (sources.max_side)() {
            0 => MAX_POSTER_SIDE,
            side => side.min(MAX_POSTER_SIDE),
        };
        let request = VideoRequest {
            reply: VideoReply {
                inbox: self.inbox.clone(),
                token,
                outcome: VideoOutcome::default(),
            },
            sources,
            file_system: Arc::clone(&self.file_system),
            path: nav.path.clone(),
            max_side,
            delay: self.preload.get_viewer_decode_delay(),
            wait: Arc::clone(&self.busy_retry_delay),
            cancel: nav.viewer_cancel.clone(),
        };
        self.navigation = Some(nav);
        self.video_job.submit(request);
    }

    /// Rust-only: the poster is in. It is presented as a picture of its own full size, so the zoom detail stays
    /// disarmed, and no edit is looked up for it.
    pub(super) fn on_video(&mut self, env: &mut PresenterEnv<'_>, token: i64, outcome: VideoOutcome) {
        let Some(mut nav) = self.take_navigation(token, |phase| matches!(phase, Phase::AwaitVideo)) else {
            return;
        };
        if !self.clock.is_navigation_current(token) {
            return;
        }
        if outcome.missing {
            self.begin_missing_run(env, &nav.path, token, true);
            return;
        }
        let current_index_now = env.catalog.current_index();
        if current_index_now >= 0 && current_index_now == env.catalog.index_of(&nav.path) {
            nav.request.index = current_index_now;
        }

        let (width, height) = outcome.info.as_ref().map_or((0, 0), shown_video_size);
        let key = ignore_case_key(&nav.path);
        match outcome.info {
            Some(info) => self.video_infos.insert(key, info),
            None => self.video_infos.remove(&key),
        };
        self.current_photo_info = Some(PhotoInfo {
            file_name: get_file_name(&nav.path).to_owned(),
            width,
            height,
            exif: None,
            raw_preview_width: 0,
            raw_preview_height: 0,
        });
        self.changes |= PresenterChanges::PHOTO_INFO;
        let changes = self.compare.clear(&env.format);
        if !changes.is_empty() {
            self.changes |= PresenterChanges::COMPARE;
        }
        self.develop.clear_current();
        match outcome.picture {
            Some((image, poster_width, poster_height)) => {
                self.assign_image(Some(image), poster_width, poster_height, Some(&nav.path), None);
            }
            None => self.assign_image(None, 0, 0, None, None),
        }
        self.sink.apply_initial_view_mode();
        self.sync_viewer_zoom_from_sink();
        self.notify_presented(env, &nav);

        let index = nav.request.index;
        let count = catalog_count(env);
        let file_name = get_file_name(&nav.path);
        let text = if width > 0 && height > 0 {
            status::with_dimensions(index, count, nav.initial_size, width, height, file_name, &env.format)
        } else {
            status::ready(index, count, nav.initial_size, file_name, &env.format)
        };
        self.update_status(text, false);
        self.finish_present(env, nav);
    }

    /// Lines 379 to 411: the viewer preview starts immediately (so it runs concurrently with the thumbnail); one worker job waits on it and sends `PresenterEvent::Preview`.
    /// In Preview loading mode with no RAM hit and nothing in flight the thumbnail is requested too (`race: Pending`; a synchronous `Err` is a `PresentFailure::Thumbnail`); otherwise `race: NotStarted`.
    pub(super) fn begin_preview_race(&mut self, env: &mut PresenterEnv<'_>, mut nav: Navigation, stat: FileStat) {
        let token = nav.token;
        let Some(key) = nav.current_key.clone() else {
            // Unreachable: the key is stored before the race starts. Fail the present instead of waiting for an event that never comes.
            let failure = PresentFailure::Preview(pr_imaging::service::PreviewError::Canceled);
            self.fail(env, nav, failure);
            return;
        };
        // Perf: start the preview decode immediately so the two run concurrently; the viewer's decode gets its own priority lane and is dropped (before it
        // starts) when a newer navigation supersedes this one.
        let delay = self.preload.get_viewer_decode_delay();
        let preview = self
            .preview_service
            .get_viewer_preview(&nav.path, &key, &nav.viewer_cancel, delay);
        let inbox = self.inbox.clone();
        self.runner.run(
            PREVIEW_WAIT_THREAD,
            Box::new(move || {
                let result: PreviewResult = catch_job(
                    || preview.wait(),
                    |text| Err(pr_imaging::service::PreviewError::Panicked(text)),
                );
                inbox.send(PresenterEvent::Preview { token, result });
            }),
        );

        let loading_mode = nav
            .settings
            .map_or(LoadingMode::Preview, |settings| settings.loading_mode);
        let mut race = ThumbnailRace::NotStarted;
        if loading_mode == LoadingMode::Preview && !nav.ram_ready && !nav.has_inflight {
            if nav.perf {
                nav.perf_thumb_start = perf::timestamp();
                PhotoReviewPerf::log().thumb_start(token, &nav.perf_path_id);
            }
            // The thumbnail key reuses this navigation's stat.
            match self.thumbnail_cache.get(&nav.path, Some(stat)) {
                Ok(request) => {
                    let inbox = self.inbox.clone();
                    self.runner.run(
                        THUMBNAIL_WAIT_THREAD,
                        Box::new(move || {
                            let result: ThumbnailResult = catch_job(
                                || request.wait(),
                                |text| Err(pr_imaging::cache::thumbnails::ThumbnailError::Panicked(text)),
                            );
                            inbox.send(PresenterEvent::Thumbnail { token, result });
                        }),
                    );
                    race = ThumbnailRace::Pending;
                }
                Err(error) => {
                    self.fail(env, nav, PresentFailure::Thumbnail(error));
                    return;
                }
            }
        }
        nav.phase = Phase::AwaitPreview { race };
        self.navigation = Some(nav);
    }

    /// The thumbnail finished (lines 413 to 450). Valid only while the race is `Pending`. A non-cancellation error is logged and counts as "no thumbnail"; a cancelled thumbnail is a `PresentFailure::Thumbnail`.
    /// With an image: show it as a placeholder (sizes from the known original dimensions or the thumbnail's own), apply the initial view mode, "loading full res" status. Race := `Shown` either way.
    pub(super) fn on_thumbnail(&mut self, env: &mut PresenterEnv<'_>, token: i64, result: ThumbnailResult) {
        let Some(mut nav) = self.take_navigation(token, |phase| {
            matches!(
                phase,
                Phase::AwaitPreview {
                    race: ThumbnailRace::Pending
                }
            )
        }) else {
            return;
        };
        // The thumbnail is only a placeholder for the preview that is already decoding: whatever the thumbnail read/decode does wrong (a damaged cache file,
        // an unexpected WIC/COM failure) must not fail an image whose preview is fine. Treat a fault as "no thumbnail" and carry on.
        let thumbnail = match result {
            Ok(thumbnail) => thumbnail,
            Err(error) if thumbnail_error_is_canceled(&error) => {
                self.fail(env, nav, PresentFailure::Thumbnail(error));
                return;
            }
            Err(error) => {
                AppLog::global().error(
                    &format!("ShowImage thumbnail failed token={token} path={}", nav.path),
                    Some(&error),
                );
                None
            }
        };
        if nav.perf {
            PhotoReviewPerf::log().thumb_end(token, &nav.perf_path_id, "unknown", perf::ms(nav.perf_thumb_start));
        }

        // INV-1: check the token after the wait.
        if !self.clock.is_navigation_current(token) {
            return;
        }

        if let Some(thumbnail) = thumbnail {
            // Size the placeholder like the source (if any earlier decode already told us its dimensions) so a non-Fit zoom doesn't jump when the preview replaces it.
            let known = nav
                .current_key
                .as_ref()
                .and_then(|key| self.preview_service.try_get_known_original_dimensions(key));
            let (width, height) = known.unwrap_or((thumbnail.original_width(), thumbnail.original_height()));
            // Rust-only (E3): a placeholder is never edited.
            self.develop.clear_current();
            let placeholder = Some(thumbnail.platform_image().clone());
            self.assign_image(placeholder, width, height, Some(&nav.path), None);
            if nav.perf {
                self.sink.trace_presented(token, "thumbnail", perf::timestamp());
            }
            let log = AppLog::global();
            if log.enabled() {
                log.info(&format!(
                    "ShowImage thumbnail-presented token={token} path={}",
                    nav.path
                ));
            }
            self.sink.apply_initial_view_mode();
            self.sync_viewer_zoom_from_sink();
            let text = status::loading_full_res(nav.request.index, catalog_count(env), nav.initial_size, &env.format);
            self.update_status(text, true);
        }
        // else: the source has no embedded thumbnail (or isn't a JPEG) -- nothing to show yet; the preview wait is still open.
        nav.phase = Phase::AwaitPreview {
            race: ThumbnailRace::Shown,
        };
        self.navigation = Some(nav);
    }

    /// The viewer preview finished (line 467). If the thumbnail is still `Pending` the race becomes `Abandoned` (the thumbnail keeps warming its cache; its event is dropped).
    /// `Err(e)`: `fail(PresentFailure::Preview(e))`. `Ok(image)`: `present_preview`.
    pub(super) fn on_preview(&mut self, env: &mut PresenterEnv<'_>, token: i64, result: PreviewResult) {
        let Some(mut nav) = self.take_navigation(token, |phase| matches!(phase, Phase::AwaitPreview { .. })) else {
            return;
        };
        if let Phase::AwaitPreview { race } = &mut nav.phase {
            if *race == ThumbnailRace::Pending {
                *race = ThumbnailRace::Abandoned;
            }
        }
        match result {
            Ok(image) => self.present_preview(env, nav, image),
            Err(error) => self.fail(env, nav, PresentFailure::Preview(error)),
        }
    }

    /// Lines 467 to 511, the step-5 body shared by the RAM-hit path and `on_preview`: record the cache hit, drop a superseded present, rebase the index on the catalog,
    /// set photo info and the image, `sink.on_presented(path)` and the hook, then the preload kick (deferred one frame when `defer_next_preload_kick` is set, else at once; fire and forget),
    /// then `after_preview_presented`.
    pub(super) fn present_preview(&mut self, env: &mut PresenterEnv<'_>, mut nav: Navigation, image: PreviewImage) {
        let token = nav.token;
        if nav.ram_ready {
            self.metrics.record_cache_hit();
        }
        // INV-1: check the token after the wait.
        if !self.clock.is_navigation_current(token) {
            return;
        }
        // The background readability probe may have removed other files while this image decoded. It keeps the current entry by path, so re-read its index for preload/status.
        // Both sides are -1 when the entry itself left the catalog meanwhile: that is not "still current".
        let current_index_now = env.catalog.current_index();
        if current_index_now >= 0 && current_index_now == env.catalog.index_of(&nav.path) {
            nav.request.index = current_index_now;
        }

        let perf_log = PhotoReviewPerf::log();
        let perf_assign = if nav.perf { perf::timestamp() } else { 0 };
        let ui_assign = Instant::now();

        self.current_photo_info = Some(PhotoInfo::from_image(&nav.path, image.as_ref()));
        self.changes |= PresenterChanges::PHOTO_INFO;
        self.update_current_image(
            Some(image.platform_image().clone()),
            image.original_width(),
            image.original_height(),
            Some(&nav.path),
        );

        self.metrics.record_ui_assign(elapsed_ms(ui_assign));
        if nav.perf {
            nav.perf_assigned = perf::timestamp();
            let assign_ms = (nav.perf_assigned - perf_assign) as f64 * 1000.0 / perf::STOPWATCH_FREQUENCY as f64;
            perf_log.assign(token, assign_ms, image.pixel_width(), image.pixel_height());
        }

        let log = AppLog::global();
        if log.enabled() {
            let mode = nav
                .settings
                .map_or(LoadingMode::Preview, |settings| settings.loading_mode);
            log.info(&format!(
                "ShowImage preview-presented token={token} path={} mode={mode:?}",
                nav.path
            ));
        }

        self.notify_presented(env, &nav);

        nav.image = Some(image);
        self.after_preview_presented(env, nav);
    }

    /// `sink.on_presented`, the hook, then the preload kick (deferred one frame at startup, or held).
    fn notify_presented(&mut self, env: &mut PresenterEnv<'_>, nav: &Navigation) {
        let token = nav.token;
        let perf_log = PhotoReviewPerf::log();
        self.sink.on_presented(&nav.path);
        if let Some(hook) = self.on_presented_hook.as_mut() {
            hook(&nav.path);
        }

        let perf_kick = if nav.perf { perf::timestamp() } else { 0 };
        if nav.perf {
            perf_log.post_start(token, "preloadKick");
        }
        let index = nav.request.index;
        let hold = self.hold_preload_kick;
        if hold {
            self.held_kick = Some((token, index, nav.previous_navigation_path.clone()));
        }
        let scheduler = self
            .ui_scheduler
            .clone()
            .filter(|_| !hold && self.defer_next_preload_kick);
        match scheduler {
            Some(scheduler) => {
                // Startup: the launch image's frame first, then preloading. The flag is consumed NOW (when the event is posted), not when it runs.
                self.defer_next_preload_kick = false;
                let inbox = self.inbox.clone();
                scheduler.post(Box::new(move || {
                    inbox.send(PresenterEvent::FrameYielded {
                        token,
                        purpose: YieldPurpose::DeferredKick { index },
                    });
                }));
            }
            None if !hold => self.kick_preload(env, index, nav.previous_navigation_path.as_deref()),
            None => {}
        }
        if nav.perf {
            perf_log.post_end(token, "preloadKick", perf::ms(perf_kick));
        }
    }

    /// The deferred preload kick came due (the C# `await ui.YieldAsync()` returned inside `FireAndLog`): `preload.preload_around(index)` only if
    /// `clock.is_navigation_current(token)`; otherwise the kick is dropped (the newer navigation kicks its own).
    pub(super) fn on_deferred_kick_due(&mut self, env: &mut PresenterEnv<'_>, token: i64, index: i32) {
        if self.clock.is_navigation_current(token) {
            self.kick_preload(env, index, None);
        }
    }

    /// Fire and forget: the run continues on the scheduler's own workers.
    pub(super) fn kick_preload(&mut self, env: &mut PresenterEnv<'_>, index: i32, previous: Option<&str>) {
        self.preload.catalog_changed(env.catalog);
        drop(self.preload.preload_around(index));
        self.prefetch_edit(env.catalog, index, previous);
    }

    /// Rust-only (E3): prepares the edit of the neighbour in the direction of travel.
    fn prefetch_edit(&mut self, catalog: &ReviewCatalog, index: i32, previous: Option<&str>) {
        if self.multi_view_visible() {
            return;
        }
        let backwards = previous.is_some_and(|previous| catalog.index_of(previous) > index);
        let step = |at: i32| {
            if backwards {
                at.checked_sub(1)
            } else {
                at.checked_add(1)
            }
        };
        let mut next = step(index);
        while let Some(slot) = next
            .and_then(|next| usize::try_from(next).ok())
            .filter(|slot| *slot < catalog.count())
        {
            // A video has no edit, and looking one up would read the file.
            let path = catalog.path_at(slot);
            if !is_video_path(path) {
                self.develop.prefetch(path);
                break;
            }
            next = next.and_then(step);
        }
    }
}
