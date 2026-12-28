//! Rust-only (workspace plan W2): the source order of the workspace thumbnails over fakes (no WIC), and that a file the
//! embedded reader holds can still be renamed, moved and deleted (a `TempRoot` file).

use std::sync::{Arc, Mutex};

use pr_app::coordinators::thumbnail_loader::{Effort, Loaded, ThumbOrigin, ThumbRequest, ThumbnailSource};
use pr_app::video::{VideoFailure, VideoFrame, VideoThumbnailSource};
use pr_core::abstractions::{FileStat, FileSystem, ReadSeek, SourceReadPriority};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, PlatformImage, SourceBytes,
};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::embedded_thumbnail::{
    EmbeddedThumbnailBackend, EmbeddedThumbnailBitmap, EmbeddedThumbnailFrame, ThumbnailBackendError,
};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::service::PreviewImage;
use pr_shell::composition::workspace_thumbnails::{ThumbnailDeps, WorkspaceThumbnailSource};
use pr_test_support::{FakeFileSystem, FsOp, TempRoot};
use pr_turbojpeg::decoder::{FineScaleError, FineScaler};

type OnOpen = Box<dyn Fn() + Send + Sync>;

/// A JPEG of 6000 x 4000 with a 160 x 120 thumbnail (or none). `on_open` runs while the stream is held.
struct Backend {
    has_thumbnail: bool,
    on_open: Option<OnOpen>,
}

struct Frame {
    has_thumbnail: bool,
    _stream: Box<dyn ReadSeek>,
}

struct Bitmap;

impl EmbeddedThumbnailBitmap for Bitmap {
    fn size(&mut self) -> Result<(u32, u32), ThumbnailBackendError> {
        Ok((160, 120))
    }

    fn copy_pbgra(&mut self, dst: &mut [u8], _stride: usize) -> Result<(), ThumbnailBackendError> {
        dst.fill(255);
        Ok(())
    }
}

impl EmbeddedThumbnailFrame for Frame {
    fn main_size(&mut self) -> Result<(u32, u32), ThumbnailBackendError> {
        Ok((6000, 4000))
    }

    fn thumbnail(&mut self) -> Option<Box<dyn EmbeddedThumbnailBitmap>> {
        self.has_thumbnail
            .then(|| Box::new(Bitmap) as Box<dyn EmbeddedThumbnailBitmap>)
    }

    fn orientation(&mut self) -> i32 {
        1
    }
}

impl EmbeddedThumbnailBackend for Backend {
    fn open(
        &self,
        stream: Box<dyn ReadSeek>,
    ) -> Result<Option<Box<dyn EmbeddedThumbnailFrame>>, ThumbnailBackendError> {
        if let Some(on_open) = &self.on_open {
            on_open();
        }
        Ok(Some(Box::new(Frame {
            has_thumbnail: self.has_thumbnail,
            _stream: stream,
        })))
    }
}

/// Records the requested sizes.
#[derive(Default)]
struct Scaler(Mutex<Vec<(i32, i32)>>);

impl FineScaler for Scaler {
    fn resize(&self, source: &PixelBuffer, width: i32, height: i32) -> Result<PixelBuffer, FineScaleError> {
        self.0.lock().unwrap().push((width, height));
        PixelBuffer::allocate(width, height, source.layout()).map_err(|_| FineScaleError::OutOfMemory)
    }
}

/// A preview that claims a size without holding that many pixels.
struct HugePreview(PlatformImage);

impl DecodedImageView for HugePreview {
    fn pixel_width(&self) -> i32 {
        5000
    }
    fn pixel_height(&self) -> i32 {
        4000
    }
    fn downscaled(&self) -> bool {
        false
    }
    fn orientation(&self) -> i32 {
        1
    }
    fn estimated_bytes(&self) -> i64 {
        80_000_000
    }
    fn platform_image(&self) -> &PlatformImage {
        &self.0
    }
}

fn image(width: i32, height: i32) -> Arc<dyn DecodedImageView> {
    let pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).unwrap();
    Arc::new(
        DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            width,
            height,
            0,
            DecodedImageOptions::default(),
        )
        .unwrap(),
    )
}

/// Answers every video the same way and records `(path, max_side)`.
struct Videos {
    answer: Result<(u32, u32), VideoFailure>,
    calls: Mutex<Vec<(String, u32)>>,
}

impl Videos {
    fn new(answer: Result<(u32, u32), VideoFailure>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl VideoThumbnailSource for Videos {
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
        self.calls.lock().unwrap().push((path.to_owned(), max_side));
        self.answer.map(|(width, height)| VideoFrame {
            pixels: Arc::new(vec![255; (width * height * 4) as usize]),
            width,
            height,
            generation: 0,
        })
    }
}

struct Setup {
    videos: Arc<Videos>,
    preview: Option<PreviewImage>,
    has_thumbnail: bool,
    on_open: Option<OnOpen>,
    cached: Option<SourceBytes>,
    /// The box decode fails with this.
    decode_error: Option<fn() -> DecodeError>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            videos: Videos::new(Ok((320, 180))),
            preview: None,
            has_thumbnail: true,
            on_open: None,
            cached: None,
            decode_error: None,
        }
    }
}

struct Built {
    source: WorkspaceThumbnailSource,
    decodes: Arc<Mutex<Vec<DecodeRequest>>>,
    scaler: Arc<Scaler>,
}

fn build(fs: Arc<dyn FileSystem>, setup: Setup) -> Built {
    let decodes = Arc::new(Mutex::new(Vec::new()));
    let scaler = Arc::new(Scaler::default());
    let log = Arc::clone(&decodes);
    let Setup {
        videos,
        preview,
        has_thumbnail,
        on_open,
        cached,
        decode_error,
    } = setup;
    let source = WorkspaceThumbnailSource::new(ThumbnailDeps {
        fs,
        embedded: Arc::new(Backend { has_thumbnail, on_open }),
        codec: PixelBufferImageCodec::shared(),
        preview: Arc::new(move |_: &str, _: &FileStat| preview.clone()),
        source_bytes: Arc::new(move |_: &str| cached.clone()),
        decode: Arc::new(
            move |request: &DecodeRequest, _: &CancelToken| -> Result<Arc<dyn DecodedImageView>, DecodeError> {
                log.lock().unwrap().push(request.clone());
                match decode_error {
                    Some(error) => Err(error()),
                    None => Ok(image(320, 213)),
                }
            },
        ),
        scaler: Arc::clone(&scaler) as Arc<dyn FineScaler>,
        video: videos,
    });
    Built {
        source,
        decodes,
        scaler,
    }
}

fn files(names: &[&str]) -> Arc<FakeFileSystem> {
    let fs = Arc::new(FakeFileSystem::new());
    for name in names {
        fs.add_file(name, b"data");
    }
    fs
}

fn load(built: &Built, path: &str, effort: Effort) -> Option<(i32, i32, ThumbOrigin)> {
    let request = ThumbRequest {
        path: path.to_owned(),
        stat: None,
    };
    match built.source.load(&request, effort, &CancelToken::new()) {
        Loaded::Thumb(thumb) => Some((thumb.pixels.width(), thumb.pixels.height(), thumb.origin)),
        Loaded::Nothing | Loaded::Later => None,
    }
}

#[test]
fn a_video_is_asked_of_its_own_source_and_only_at_full_effort() {
    let fs = files(&[r"C:\p\clip.mp4"]);
    let videos = Videos::new(Ok((320, 180)));
    let built = build(
        fs.clone(),
        Setup {
            videos: Arc::clone(&videos),
            preview: Some(image(300, 200)),
            ..Setup::default()
        },
    );
    assert_eq!(load(&built, r"C:\p\clip.mp4", Effort::Preview), None);
    assert_eq!(load(&built, r"C:\p\clip.mp4", Effort::Cheap), None);
    assert!(videos.calls.lock().unwrap().is_empty());
    assert_eq!(
        load(&built, r"C:\p\clip.mp4", Effort::Full),
        Some((320, 180, ThumbOrigin::Decoded))
    );
    assert_eq!(*videos.calls.lock().unwrap(), [(r"C:\p\clip.mp4".to_owned(), 320)]);
    assert_eq!(fs.count(FsOp::OpenRead), 0);
    assert!(built.decodes.lock().unwrap().is_empty());
}

#[test]
fn a_video_without_a_thumbnail_shows_one_film_placeholder() {
    let built = build(
        files(&[r"C:\p\a.mp4", r"C:\p\b.mov"]),
        Setup {
            videos: Videos::new(Err(VideoFailure::Unsupported)),
            ..Setup::default()
        },
    );
    let placeholder = |path: &str| {
        let request = ThumbRequest {
            path: path.to_owned(),
            stat: None,
        };
        match built.source.load(&request, Effort::Full, &CancelToken::new()) {
            Loaded::Thumb(thumb) => thumb.pixels,
            other => panic!("expected a picture, got {other:?}"),
        }
    };
    let first = placeholder(r"C:\p\a.mp4");
    assert_eq!((first.width(), first.height()), (320, 180));
    assert!(Arc::ptr_eq(&first, &placeholder(r"C:\p\b.mov")));
}

#[test]
fn a_video_that_cannot_be_read_now_is_asked_again() {
    let built = build(
        files(&[r"C:\p\a.mp4"]),
        Setup {
            videos: Videos::new(Err(VideoFailure::Io)),
            ..Setup::default()
        },
    );
    let request = ThumbRequest {
        path: r"C:\p\a.mp4".to_owned(),
        stat: None,
    };
    let loaded = built.source.load(&request, Effort::Full, &CancelToken::new());
    assert!(matches!(loaded, Loaded::Later), "{loaded:?}");
}

#[test]
fn a_preview_in_ram_is_used_and_no_file_is_opened() {
    let fs = files(&[r"C:\p\a.jpg"]);
    let built = build(
        fs.clone(),
        Setup {
            preview: Some(image(300, 200)),
            ..Setup::default()
        },
    );
    assert_eq!(
        load(&built, r"C:\p\a.jpg", Effort::Full),
        Some((300, 200, ThumbOrigin::Preview))
    );
    assert_eq!(fs.count(FsOp::OpenRead), 0);
    assert!(built.decodes.lock().unwrap().is_empty());
}

#[test]
fn a_large_preview_is_scaled_to_320_on_the_long_side() {
    let built = build(
        files(&[r"C:\p\a.jpg"]),
        Setup {
            preview: Some(image(640, 480)),
            ..Setup::default()
        },
    );
    assert_eq!(
        load(&built, r"C:\p\a.jpg", Effort::Cheap),
        Some((320, 240, ThumbOrigin::Preview))
    );
    assert_eq!(*built.scaler.0.lock().unwrap(), [(320, 240)]);
}

#[test]
fn a_jpeg_without_preview_uses_the_embedded_thumbnail_without_its_bars() {
    let built = build(files(&[r"C:\p\a.JPG"]), Setup::default());
    assert_eq!(
        load(&built, r"C:\p\a.JPG", Effort::Full),
        Some((160, 107, ThumbOrigin::Embedded))
    );
    assert!(built.decodes.lock().unwrap().is_empty());
}

#[test]
fn a_preview_over_16_megapixels_is_skipped() {
    let pixels = PixelBuffer::allocate(1, 1, PixelLayout::Bgr32).unwrap();
    let built = build(
        files(&[r"C:\p\a.jpg"]),
        Setup {
            preview: Some(Arc::new(HugePreview(PlatformImage::Pixels(Arc::new(pixels))))),
            ..Setup::default()
        },
    );
    assert_eq!(
        load(&built, r"C:\p\a.jpg", Effort::Cheap),
        Some((160, 107, ThumbOrigin::Embedded))
    );
}

#[test]
fn a_jpeg_without_embedded_thumbnail_decodes_only_at_full_effort() {
    let built = build(
        files(&[r"C:\p\a.jpg"]),
        Setup {
            has_thumbnail: false,
            ..Setup::default()
        },
    );
    assert_eq!(load(&built, r"C:\p\a.jpg", Effort::Cheap), None);
    assert!(built.decodes.lock().unwrap().is_empty());
    assert_eq!(
        load(&built, r"C:\p\a.jpg", Effort::Full),
        Some((320, 213, ThumbOrigin::Decoded))
    );
}

#[test]
fn raw_and_png_skip_the_embedded_reader_and_decode_into_the_small_box() {
    let fs = files(&[r"C:\p\a.cr3", r"C:\p\b.png"]);
    let built = build(fs.clone(), Setup::default());
    for path in [r"C:\p\a.cr3", r"C:\p\b.png"] {
        assert_eq!(load(&built, path, Effort::Cheap), None);
        assert_eq!(load(&built, path, Effort::Full), Some((320, 213, ThumbOrigin::Decoded)));
    }
    assert_eq!(fs.count(FsOp::OpenRead), 0);
    let decodes = built.decodes.lock().unwrap();
    assert_eq!(decodes.len(), 2);
    assert_eq!((decodes[0].target_width, decodes[0].target_height), (320, 320));
    assert_eq!(decodes[0].priority, SourceReadPriority::Preload);
    assert!(decodes[0].bytes.is_none());
}

#[test]
fn only_a_failure_of_the_file_itself_is_reported_as_nothing() {
    let answer = |error: fn() -> DecodeError| {
        let built = build(
            files(&[r"C:\p\a.png"]),
            Setup {
                decode_error: Some(error),
                ..Setup::default()
            },
        );
        let request = ThumbRequest {
            path: r"C:\p\a.png".to_owned(),
            stat: None,
        };
        built.source.load(&request, Effort::Full, &CancelToken::new())
    };
    let transient: [fn() -> DecodeError; 3] = [DecodeError::busy, DecodeError::memory_admission, || {
        DecodeError::Io(std::io::Error::other("share dropped"))
    }];
    for error in transient {
        assert!(matches!(answer(error), Loaded::Later), "{:?}", error());
    }
    let corrupt = answer(|| DecodeError::InvalidData {
        message: "corrupt".to_owned(),
    });
    assert!(matches!(corrupt, Loaded::Nothing));
}

#[test]
fn cached_source_bytes_are_handed_to_the_decoder() {
    let bytes: SourceBytes = Arc::from(&b"data"[..]);
    let built = build(
        files(&[r"C:\p\a.png"]),
        Setup {
            cached: Some(Arc::clone(&bytes)),
            ..Setup::default()
        },
    );
    assert!(load(&built, r"C:\p\a.png", Effort::Full).is_some());
    assert_eq!(built.decodes.lock().unwrap()[0].bytes.as_ref(), Some(&bytes));
}

#[test]
fn a_missing_file_or_a_canceled_token_loads_nothing() {
    let fs = files(&[r"C:\p\a.jpg"]);
    let built = build(fs.clone(), Setup::default());
    assert_eq!(load(&built, r"C:\p\gone.png", Effort::Full), None);
    let canceled = CancelToken::new();
    canceled.cancel();
    let request = ThumbRequest {
        path: r"C:\p\a.jpg".to_owned(),
        stat: None,
    };
    assert!(matches!(
        built.source.load(&request, Effort::Full, &canceled),
        Loaded::Later
    ));
    assert_eq!(fs.count(FsOp::OpenRead), 0);
    assert!(built.decodes.lock().unwrap().is_empty());
}

#[test]
fn rename_move_and_delete_succeed_while_the_embedded_reader_holds_the_file() {
    let temp = TempRoot::new("ws-thumb-share");
    let photo = temp.join("a.jpg");
    std::fs::write(&photo, b"data").unwrap();
    std::fs::create_dir(temp.join("moved")).unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let on_open: OnOpen = {
        let (results, photo) = (Arc::clone(&results), photo.clone());
        let renamed = temp.join("b.jpg");
        let moved = temp.join("moved").join("b.jpg");
        Box::new(move || {
            let steps: [std::io::Result<()>; 3] = [
                std::fs::rename(&photo, &renamed),
                std::fs::rename(&renamed, &moved),
                std::fs::remove_file(&moved),
            ];
            results
                .lock()
                .unwrap()
                .extend(steps.map(|step| step.map_err(|e| e.to_string())));
        })
    };
    let built = build(
        Arc::new(PhysicalFileSystem),
        Setup {
            on_open: Some(on_open),
            ..Setup::default()
        },
    );
    assert!(load(&built, photo.to_str().unwrap(), Effort::Cheap).is_some());
    assert_eq!(*results.lock().unwrap(), [Ok(()), Ok(()), Ok(())]);
}

#[test]
fn looking_for_a_preview_touches_no_file() {
    let fs = files(&[r"C:\p\a.jpg"]);
    let without = build(fs.clone(), Setup::default());
    assert_eq!(load(&without, r"C:\p\a.jpg", Effort::Preview), None);
    assert!(without.decodes.lock().unwrap().is_empty());
    assert_eq!(fs.count(FsOp::OpenRead), 0);

    let with = build(
        fs.clone(),
        Setup {
            preview: Some(image(300, 200)),
            ..Setup::default()
        },
    );
    let stat = fs.get_file_stat(std::path::Path::new(r"C:\p\a.jpg"));
    assert!(stat.is_some());
    let request = ThumbRequest {
        path: r"C:\p\a.jpg".to_owned(),
        stat,
    };
    let loaded = with.source.load(&request, Effort::Preview, &CancelToken::new());
    assert!(matches!(loaded, Loaded::Thumb(thumb) if thumb.origin == ThumbOrigin::Preview));
    assert_eq!(fs.count(FsOp::OpenRead), 0);
}
