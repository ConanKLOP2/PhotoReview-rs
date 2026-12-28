//! "Show videos": listing, the poster instead of a decode, open by path, sibling folders, Survey. Rust-only, no C#
//! counterpart.

use crate::support;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::presenter::state::VideoPresentSources;
use pr_app::coordinators::sibling_navigator::{SiblingFolderNavigator, SiblingSearch};
use pr_app::video::{VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoThumbnailSource};
use pr_app::viewmodels::main::VideoSettingsStore;
use pr_app::viewmodels::survey::{SurveyMarks, survey_paths};
use pr_core::catalog::explorer_types::{ExplorerGroupState, ExplorerOrderStatus, ExplorerViewSnapshot};
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::snapshot_validator::try_validate;
use pr_core::catalog::types::CatalogEntry;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::RawPairMode;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_test_support::TempRoot;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::{Gate, SizedDecoder, TIMEOUT, lock};

const SHOW: &str = "Feature.Video.Show";

/// Every file a decoder was asked about.
struct RecordingDecoder {
    inner: Arc<SizedDecoder>,
    asked: Mutex<Vec<String>>,
}

impl ImageDecoder for RecordingDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        lock(&self.asked).push(request.path.to_string_lossy().into_owned());
        self.inner.decode(request)
    }

    fn read_info(&self, path: &str) -> Result<ImageInfo, DecodeError> {
        lock(&self.asked).push(path.to_owned());
        self.inner.read_info(path)
    }
}

/// A 1920 x 1080 video of 12 seconds with a 4 x 2 poster.
#[derive(Default)]
struct FakeVideos {
    thumbnails: Mutex<Vec<(String, u32)>>,
    infos: Mutex<Vec<String>>,
    no_thumbnail: AtomicBool,
    gate: Mutex<Option<Arc<Gate>>>,
    info_gate: Mutex<Option<Arc<Gate>>>,
    /// Videos the presenter asked a worker about: it reads the decode box once for each.
    asked: AtomicUsize,
}

impl VideoInfoSource for FakeVideos {
    fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure> {
        lock(&self.infos).push(MainEnv::leaf(path));
        let gate = lock(&self.info_gate).clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        Ok(VideoInfo {
            duration: Duration::from_secs(12),
            width: 1920,
            height: 1080,
            fps: 29.97,
            codec: "H.264".to_owned(),
            ..VideoInfo::default()
        })
    }
}

impl VideoThumbnailSource for FakeVideos {
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
        lock(&self.thumbnails).push((MainEnv::leaf(path), max_side));
        let gate = lock(&self.gate).clone();
        if let Some(gate) = gate {
            gate.wait();
        }
        if self.no_thumbnail.load(Ordering::SeqCst) {
            return Err(VideoFailure::Unsupported);
        }
        Ok(VideoFrame {
            pixels: Arc::new(vec![7; 4 * 2 * 4]),
            width: 4,
            height: 2,
            generation: 0,
        })
    }
}

#[derive(Default)]
struct FakeStore(Mutex<bool>);

impl VideoSettingsStore for FakeStore {
    fn load(&self) -> bool {
        *lock(&self.0)
    }

    fn save(&self, show: bool) -> io::Result<()> {
        *lock(&self.0) = show;
        Ok(())
    }
}

struct Rig {
    env: MainEnv,
    videos: Arc<FakeVideos>,
    store: Arc<FakeStore>,
    decoder: Arc<RecordingDecoder>,
}

impl Rig {
    fn new(show: bool) -> Self {
        let mut rig = Self::unread(show);
        rig.env.settle();
        rig
    }

    /// The switch is saved as `show` and the worker that reads it has not run yet.
    fn unread(show: bool) -> Self {
        let decoder = Arc::new(RecordingDecoder {
            inner: SizedDecoder::new(),
            asked: Mutex::new(Vec::new()),
        });
        let mut env = MainEnv::with_options(EnvOptions {
            decoder: decoder.clone(),
            ..EnvOptions::default()
        });
        let videos = Arc::new(FakeVideos::default());
        let store = Arc::new(FakeStore(Mutex::new(show)));
        let asked = Arc::clone(&videos);
        env.vm.set_video_sources(VideoPresentSources {
            info: videos.clone(),
            thumbnails: videos.clone(),
            max_side: Arc::new(move || {
                asked.asked.fetch_add(1, Ordering::SeqCst);
                4096
            }),
        });
        env.vm.set_video_settings_store(store.clone());
        Self {
            env,
            videos,
            store,
            decoder,
        }
    }

    fn current(&self) -> String {
        self.env
            .vm
            .catalog()
            .current()
            .map(|entry| MainEnv::leaf(entry.path()))
            .unwrap_or_default()
    }

    fn next(&mut self) {
        self.env.vm.next();
        self.env.settle();
    }

    /// The size of the pixel picture on screen; `None` for the opaque picture of the fake photo decoder.
    fn poster(&self) -> Option<(i32, i32)> {
        let image = self.env.vm.presenter().current_image()?;
        image.as_pixels().map(|pixels| (pixels.width(), pixels.height()))
    }

    fn decoded(&self, name: &str) -> bool {
        lock(&self.decoder.asked).iter().any(|path| MainEnv::leaf(path) == name)
    }
}

#[test]
fn with_the_switch_off_the_listing_has_the_photos_only() {
    let mut rig = Rig::new(false);
    let (folder, _) = rig.env.images("mixed", &["a.jpg", "b.mp4", "c.jpg"]);

    rig.env.open(&folder);
    rig.next();

    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
    assert!(lock(&rig.videos.infos).is_empty());
    assert!(lock(&rig.videos.thumbnails).is_empty());
}

#[test]
fn a_video_is_shown_by_its_poster_and_never_decoded() {
    let mut rig = Rig::new(true);
    let (folder, _) = rig.env.images("mixed", &["a.jpg", "b.mp4", "c.jpg"]);
    rig.env.open(&folder);

    rig.next();

    assert_eq!(rig.env.names(), ["a.jpg", "b.mp4", "c.jpg"]);
    assert_eq!(rig.current(), "b.mp4");
    assert_eq!(rig.poster(), Some((4, 2)));
    assert_eq!(*lock(&rig.videos.thumbnails), [("b.mp4".to_owned(), 1280)]);
    let info = rig.env.vm.current_video().map(|(_, info)| info.duration);
    assert_eq!(info, Some(Duration::from_secs(12)));
    let line = rig.env.vm.exif_text();
    for part in ["1920", "1080", "0:12", "29.97 fps", "H.264"] {
        assert!(line.contains(part), "{part} in {line}");
    }
    rig.next();
    assert_eq!(rig.current(), "c.jpg");
    assert!(rig.env.vm.current_video().is_none());
    assert!(rig.decoded("a.jpg"));
    assert!(!rig.decoded("b.mp4"));
}

#[test]
fn without_a_thumbnail_a_placeholder_in_the_shape_of_the_video_is_shown() {
    let mut rig = Rig::new(true);
    rig.videos.no_thumbnail.store(true, Ordering::SeqCst);
    let (folder, _) = rig.env.images("videos", &["a.mp4"]);

    rig.env.open(&folder);

    assert_eq!(rig.env.names(), ["a.mp4"]);
    // 1920 x 1080 inside 1280 x 1280.
    assert_eq!(rig.poster(), Some((1280, 720)));
    assert!(!rig.decoded("a.mp4"));
}

#[test]
fn a_poster_that_comes_after_the_next_photo_is_dropped() {
    let mut rig = Rig::new(true);
    let gate = Gate::new();
    *lock(&rig.videos.gate) = Some(Arc::clone(&gate));
    let (folder, _) = rig.env.images("mixed", &["a.jpg", "b.mp4", "c.jpg"]);
    rig.env.open(&folder);
    rig.env.vm.next();
    let videos = Arc::clone(&rig.videos);
    rig.env
        .settle_until("the poster of b", move |_| !lock(&videos.thumbnails).is_empty());

    rig.next();
    gate.open();
    assert!(rig.env.vm.presenter().wait_for_event(TIMEOUT));
    rig.env.pump();

    assert_eq!(rig.current(), "c.jpg");
    assert_eq!(rig.poster(), None);
    assert!(rig.env.vm.current_video().is_none());
}

#[test]
fn videos_passed_over_while_one_is_read_are_not_read() {
    let mut rig = Rig::new(true);
    let gate = Gate::new();
    *lock(&rig.videos.info_gate) = Some(Arc::clone(&gate));
    let (folder, _) = rig.env.images("mixed", &["a.jpg", "b.mp4", "c.mp4", "d.mp4"]);
    rig.env.open(&folder);
    rig.env.vm.next();
    let videos = Arc::clone(&rig.videos);
    rig.env
        .settle_until("the info of b", move |_| !lock(&videos.infos).is_empty());

    for (name, asked) in [("c", 2), ("d", 3)] {
        rig.env.vm.next();
        let videos = Arc::clone(&rig.videos);
        rig.env
            .settle_until(name, move |_| videos.asked.load(Ordering::SeqCst) == asked);
    }
    gate.open();
    rig.env.settle();

    assert_eq!(rig.current(), "d.mp4");
    assert_eq!(*lock(&rig.videos.infos), ["b.mp4", "d.mp4"]);
    assert_eq!(*lock(&rig.videos.thumbnails), [("d.mp4".to_owned(), 1280)]);
    assert_eq!(rig.poster(), Some((4, 2)));
}

#[test]
fn a_load_that_began_before_the_switch_was_read_still_opens_the_video_asked_for() {
    let mut rig = Rig::unread(true);
    let (folder, files) = rig.env.images("mixed", &["a.jpg", "b.mp4"]);
    rig.env
        .vm
        .open_folder(&folder, Some(&files[1]))
        .unwrap_or_else(|error| panic!("open: {error}"));

    rig.env
        .settle_holding("the switch", &["Scan"], |env| env.vm.videos_shown());
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "b.mp4"]);
    assert_eq!(rig.current(), "b.mp4");
    assert_eq!(rig.env.vm.folder_load_epoch(), 2);
}

#[test]
fn a_folder_that_already_lists_videos_is_not_loaded_again_when_the_switch_is_read() {
    let mut rig = Rig::unread(true);
    let (_, files) = rig.env.images("mixed", &["a.jpg", "b.mp4"]);

    rig.env.vm.open_path(&files[1]);
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "b.mp4"]);
    assert_eq!(rig.current(), "b.mp4");
    assert_eq!(rig.env.vm.folder_load_epoch(), 1);
}

#[test]
fn the_switch_lists_the_folder_again_and_keeps_the_photo() {
    let mut rig = Rig::new(false);
    let (folder, _) = rig.env.images("mixed", &["a.jpg", "b.mp4", "c.jpg"]);
    rig.env.open(&folder);
    rig.next();

    rig.env.vm.apply_feature(SHOW);
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "b.mp4", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
    assert!(*lock(&rig.store.0));
    assert!(rig.env.vm.feature_menu()[1].children[0].is_checked);

    rig.env.vm.apply_feature(SHOW);
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "c.jpg"]);
    assert_eq!(rig.current(), "c.jpg");
    assert!(!*lock(&rig.store.0));
}

#[test]
fn a_video_opened_with_the_switch_off_is_shown_for_its_folder_only() {
    let mut rig = Rig::new(false);
    let (folder, files) = rig.env.images("mixed", &["a.jpg", "b.mp4"]);
    let (other, _) = rig.env.images("other", &["o.jpg"]);

    rig.env.vm.open_path(&files[1]);
    rig.env.settle();

    assert_eq!(rig.env.names(), ["a.jpg", "b.mp4"]);
    assert_eq!(rig.current(), "b.mp4");
    assert!(rig.env.vm.status_text().contains("Show videos"));
    assert!(!rig.env.vm.videos_shown());

    rig.env.open(&other);
    rig.env.open(&folder);

    assert_eq!(rig.env.names(), ["a.jpg"]);
}

#[test]
fn a_sibling_folder_of_videos_counts_only_with_the_switch_on() {
    let root = TempRoot::new("video-siblings");
    for (folder, file) in [("a", "a.jpg"), ("b", "b.mp4")] {
        let folder = root.join("parent").join(folder);
        std::fs::create_dir_all(&folder).unwrap_or_else(|error| panic!("create: {error}"));
        std::fs::write(folder.join(file), [0]).unwrap_or_else(|error| panic!("write: {error}"));
    }
    let navigator = SiblingFolderNavigator::new(
        Arc::new(GenerationClock::default()),
        Arc::new(PhysicalFileSystem),
        None,
        None,
    );
    let search = SiblingSearch {
        current_folder: root.join("parent").join("a").to_string_lossy().into_owned(),
        direction: 1,
        folder_generation: 0,
    };

    assert_eq!(navigator.find_next_image_folder(&search), Ok(None));
    navigator.set_videos_listed(true);

    let found = navigator.find_next_image_folder(&search);
    assert!(
        matches!(&found, Ok(Some(folder)) if MainEnv::leaf(folder) == "b"),
        "{found:?}"
    );
}

#[test]
fn a_survey_takes_no_video() {
    let entries: Vec<CatalogEntry> = [r"C:\v\a.jpg", r"C:\v\b.mp4", r"C:\v\c.jpg"]
        .into_iter()
        .map(|path| CatalogEntry::new(path).unwrap_or_else(|error| panic!("entry: {error:?}")))
        .collect();
    let mut catalog = ReviewCatalog::new();
    catalog.reset(entries, RawPairMode::Separate, None);
    catalog.set_current(0);

    let paths = survey_paths(&catalog, &SurveyMarks::default(), None);

    assert_eq!(paths, [r"C:\v\a.jpg", r"C:\v\c.jpg"]);
}

#[test]
fn the_explorer_order_of_a_folder_with_videos_is_accepted() {
    let paths = [r"C:\v\c.jpg", r"C:\v\b.mp4", r"C:\v\a.jpg"].map(str::to_owned);
    let snapshot = ExplorerViewSnapshot {
        folder: r"C:\v".to_owned(),
        ordered_paths: paths.to_vec(),
        sort_columns: Vec::new(),
        group_state: ExplorerGroupState::None,
        status: ExplorerOrderStatus::Available,
        reason: None,
        captured_utc: DateTimeUtc::now(),
    };
    let listed = [r"C:\v\a.jpg", r"C:\v\b.mp4", r"C:\v\c.jpg"].map(str::to_owned);
    let photos = [r"C:\v\a.jpg", r"C:\v\c.jpg"].map(str::to_owned);

    assert_eq!(try_validate(&snapshot, &listed), Ok(paths.to_vec()));
    // With the switch off Explorer still lists the video.
    assert_eq!(
        try_validate(&snapshot, &photos),
        Ok(vec![paths[0].clone(), paths[2].clone()])
    );
}
