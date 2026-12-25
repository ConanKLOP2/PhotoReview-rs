//! Rust-only (Lightroom E3): `StoreEditSource` over a real `edits.json` under a `TempRoot`, and the CPU renderer.

use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_app::coordinators::develop::{
    CachedBytes, EditAnswer, EditHandle, EditLook, EditSource, StoreEditSource, is_photo_changed, render_platform_image,
};
use pr_app::coordinators::export::{ExportFailure, saved_edit};
use pr_app::coordinators::zoom_detail::same_platform_image;
use pr_core::abstractions::FileSystem;
use pr_core::edit::recipe::{CropRecipe, DevelopTone, EditRecipe};
use pr_core::edit::store::{EditStore, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::session::sha256_stream::{PortableSha256Provider, Sha256Provider, Sha256Stream};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{PlatformImage, SourceBytes};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::render_look;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_test_support::{FakeFileSystem, HookFileSystem, PathHook, TempRoot};

const BYTES: &[u8] = b"not really a picture, but the same bytes are the same photo";

fn no_cache() -> CachedBytes {
    Box::new(|_photo: &str| None)
}

fn source(root: &TempRoot, cached: CachedBytes) -> StoreEditSource {
    StoreEditSource::new(Arc::new(PhysicalFileSystem), root.join("edits.json"), cached)
}

fn store(root: &TempRoot) -> EditStore {
    EditStore::new(Arc::new(PhysicalFileSystem), root.join("edits.json"))
}

fn photo(root: &TempRoot, name: &str) -> String {
    let path = root.join(name);
    std::fs::write(&path, BYTES).expect("write the photo");
    path.to_string_lossy().into_owned()
}

fn save(root: &TempRoot, path: &str, recipe: EditRecipe) {
    let identity = identify(&mut Cursor::new(BYTES)).expect("identity");
    store(root).save(path, identity.fingerprint, &recipe).expect("save");
}

fn brighter() -> EditRecipe {
    EditRecipe {
        exposure: 100,
        ..EditRecipe::default()
    }
}

fn brighter_tone() -> EditAnswer {
    EditAnswer::Edit(EditLook {
        tone: ToneRecipe {
            exposure: 100,
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    })
}

fn half() -> CropRecipe {
    CropRecipe {
        size: 500,
        ..CropRecipe::default()
    }
}

#[test]
fn without_a_file_there_are_no_edits_and_nothing_is_created() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");

    assert_eq!(source(&root, no_cache()).lookup(&path), EditAnswer::NoEditsAtAll);

    assert!(!root.join("edits.json").exists());
    assert!(!root.join("edits.json.lock").exists());
}

#[test]
fn a_saved_recipe_is_found_and_another_photo_stays_unchanged() {
    let root = TempRoot::new("develop-source");
    let edited = photo(&root, "a.jpg");
    let other = root.join("b.jpg");
    std::fs::write(&other, b"another picture").expect("write");
    save(&root, &edited, brighter());
    let source = source(&root, no_cache());

    assert_eq!(source.lookup(&edited), brighter_tone());
    assert_eq!(source.lookup(&other.to_string_lossy()), EditAnswer::Unchanged);
}

#[test]
fn a_copy_under_another_name_gets_its_own_entry() {
    let root = TempRoot::new("develop-source");
    let edited = photo(&root, "a.jpg");
    save(&root, &edited, brighter());
    let copy = photo(&root, "copy.jpg");

    assert_eq!(source(&root, no_cache()).lookup(&copy), brighter_tone());

    let book = store(&root).load().expect("load");
    assert_eq!(book.entry(&copy).map(|entry| entry.recipe.clone()), Some(brighter()));
}

const DAMAGED: &[u8] = b"damaged";
const NEWER: &[u8] = br#"{"version": 2, "edits": []}"#;

/// A source over `edits.json` holding `content`, one photo, and the count of the reads of `edits.json`. The files are on
/// a fake disk; the paths are under `root` for the lock file of the store, which is a real one.
fn refused(root: &TempRoot, content: &[u8]) -> (StoreEditSource, Arc<FakeFileSystem>, String, Arc<AtomicUsize>) {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(root.join("edits.json"), content);
    let photo = root.join("a.jpg");
    disk.add_file(&photo, BYTES);
    let reads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&reads);
    let files = Arc::new(HookFileSystem::new(Arc::clone(&disk)));
    let hook: PathHook = Arc::new(move |path: &Path| {
        if path.ends_with("edits.json") {
            counted.fetch_add(1, Ordering::SeqCst);
        }
        None
    });
    files.set_open_read_hook(Some(hook));
    let source = StoreEditSource::new(files, root.join("edits.json"), no_cache());
    (source, disk, photo.to_string_lossy().into_owned(), reads)
}

fn content_of(disk: &FakeFileSystem, path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.open_read_shared(path, 4096)
        .expect("open")
        .read_to_end(&mut bytes)
        .expect("read");
    bytes
}

#[test]
fn a_damaged_or_newer_file_is_not_taken_for_no_edits_and_is_left_as_it_is() {
    for content in [DAMAGED, NEWER] {
        let root = TempRoot::new("develop-source");
        let (source, disk, path, reads) = refused(&root, content);

        assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
        assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
        assert_eq!(saved_edit(Some(&source), &path), Err(ExportFailure::EditUnreadable));
        assert_eq!(reads.load(Ordering::SeqCst), 1);

        // Edit mode reads the file itself, and refuses too.
        assert!(source.open(&path).is_err());
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(content_of(&disk, &root.join("edits.json")), content);
    }
}

#[test]
fn a_stored_version_alone_is_not_an_edit_but_the_store_is_not_empty() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let identity = identify(&mut Cursor::new(BYTES)).expect("identity");
    store(&root)
        .add_version(&path, identity.fingerprint, "v", &brighter())
        .expect("add");

    assert_eq!(source(&root, no_cache()).lookup(&path), EditAnswer::Unchanged);
}

#[test]
fn a_reset_reads_a_refused_file_again() {
    for content in [DAMAGED, NEWER] {
        let root = TempRoot::new("develop-source");
        let (source, disk, path, reads) = refused(&root, content);
        assert_eq!(source.lookup(&path), EditAnswer::Unreadable);

        disk.add_file(root.join("edits.json"), br#"{"version": 1, "edits": []}"#);
        assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
        source.reset();

        assert_eq!(source.lookup(&path), EditAnswer::NoEditsAtAll);
        assert_eq!(reads.load(Ordering::SeqCst), 2);
    }
}

#[test]
fn an_edit_of_a_newer_process_is_neither_shown_nor_opened() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let develop = DevelopTone {
        highlights: 5,
        ..DevelopTone::default()
    };
    save(&root, &path, EditRecipe { develop, ..brighter() });
    let file = root.join("edits.json");
    let text = std::fs::read_to_string(&file).expect("read");
    std::fs::write(&file, text.replace(r#""highlights": 5"#, r#""process": 2"#)).expect("write");
    let source = source(&root, no_cache());

    assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
    assert_eq!(saved_edit(Some(&source), &path), Err(ExportFailure::EditUnreadable));
    assert!(source.open(&path).is_err());
}

#[test]
fn a_crop_alone_is_an_edit() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(
        &root,
        &path,
        EditRecipe {
            crop: Some(half()),
            ..EditRecipe::default()
        },
    );

    let expected = EditLook {
        crop: Some(half()),
        ..EditLook::default()
    };
    assert_eq!(source(&root, no_cache()).lookup(&path), EditAnswer::Edit(expected));
}

#[test]
fn a_look_gives_the_cropped_size_of_the_upright_photo_and_keeps_an_unknown_one() {
    let look = EditLook {
        crop: Some(CropRecipe {
            ratio_width: 3,
            ratio_height: 2,
            ..CropRecipe::default()
        }),
        ..EditLook::default()
    };
    // A portrait photo (orientation already applied).
    assert_eq!(look.size(4000, 6000), (4000, 2667));
    assert_eq!(look.size(0, 6000), (0, 6000));
    assert_eq!(EditLook::default().size(4000, 6000), (4000, 6000));
    let tiny = EditLook {
        crop: Some(CropRecipe {
            size: -7,
            ..CropRecipe::default()
        }),
        ..look
    };
    assert_eq!(tiny.size(1, 1), (1, 1));
    assert_eq!(tiny.size(6000, 4000), (6, 4));
}

#[test]
fn the_renderer_cuts_the_pixels_and_keeps_a_full_crop_as_the_base() {
    let mut pixels = PixelBuffer::allocate(4, 2, PixelLayout::Bgr32).expect("buffer");
    pixels.bytes_mut().expect("bytes").fill(100);
    let base = PlatformImage::Pixels(Arc::new(pixels));
    let look = |crop| EditLook {
        crop: Some(crop),
        ..EditLook::default()
    };

    let cut = render_platform_image(&base, &look(half()), RenderScale::FULL, &CancelToken::none())
        .expect("render")
        .expect("a new image");
    let cut = cut.as_pixels().expect("pixels");
    assert_eq!((cut.width(), cut.height()), (2, 1));

    // The photo's own 2:1: every pixel stays, and the answer still replaces a smaller crop on screen.
    let same = CropRecipe {
        ratio_width: 2,
        ratio_height: 1,
        ..CropRecipe::default()
    };
    let full = render_platform_image(&base, &look(same), RenderScale::FULL, &CancelToken::none())
        .expect("render")
        .expect("the base");
    assert!(same_platform_image(&full, &base));
}

#[test]
fn a_look_that_changes_no_pixel_still_answers_with_the_base() {
    let mut pixels = PixelBuffer::allocate(4, 2, PixelLayout::Bgr32).expect("buffer");
    pixels.bytes_mut().expect("bytes").fill(100);
    let base = PlatformImage::Pixels(Arc::new(pixels));

    // One step of a curve point is less than half a level everywhere: the tables are the identity.
    for (point, value) in [(0, 1), (0, -1), (1, 1), (1, -1), (2, 1), (2, -1)] {
        let mut look = EditLook::default();
        look.develop.curve[point] = value;
        assert!(!look.is_neutral());
        assert!(
            render_look(base.as_pixels().expect("pixels"), &look)
                .expect("render")
                .is_none(),
            "point {point} at {value} changes a pixel"
        );

        let shown = render_platform_image(&base, &look, RenderScale::FULL, &CancelToken::none())
            .expect("render")
            .expect("the base");

        assert!(same_platform_image(&shown, &base));
    }
}

#[test]
fn the_file_is_read_again_only_after_a_reset() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let source = source(&root, no_cache());
    assert_eq!(source.lookup(&path), EditAnswer::NoEditsAtAll);

    save(&root, &path, brighter());
    assert_eq!(source.lookup(&path), EditAnswer::NoEditsAtAll);
    source.reset();

    assert_eq!(source.lookup(&path), brighter_tone());
}

#[test]
fn bytes_in_ram_are_used_without_opening_the_file() {
    let root = TempRoot::new("develop-source");
    let missing = root.join("gone.jpg").to_string_lossy().into_owned();
    save(&root, &missing, brighter());
    let bytes: SourceBytes = Arc::from(BYTES);
    let source = source(&root, Box::new(move |_photo: &str| Some(Arc::clone(&bytes))));

    assert_eq!(source.lookup(&missing), brighter_tone());
}

#[test]
fn the_renderer_builds_a_new_image_and_leaves_the_base() {
    let mut pixels = PixelBuffer::allocate(2, 2, PixelLayout::Bgr32).expect("buffer");
    pixels.bytes_mut().expect("bytes").fill(100);
    let base = PlatformImage::Pixels(Arc::new(pixels));
    let tone = EditLook {
        tone: ToneRecipe {
            exposure: 100,
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    };

    let edited = render_platform_image(&base, &tone, RenderScale::FULL, &CancelToken::none())
        .expect("render")
        .expect("a new image");

    let edited = edited.as_pixels().expect("pixels").bytes().expect("bytes");
    assert!(edited[0] > 100);
    let base_bytes = base.as_pixels().expect("pixels").bytes().expect("bytes");
    assert!(base_bytes.iter().all(|byte| *byte == 100));
    assert!(
        render_platform_image(&base, &EditLook::default(), RenderScale::FULL, &CancelToken::none())
            .expect("render")
            .is_none()
    );
    let opaque = PlatformImage::Opaque(Arc::new(0_u8));
    assert!(
        render_platform_image(&opaque, &tone, RenderScale::FULL, &CancelToken::none())
            .expect("render")
            .is_none()
    );
}

#[test]
fn a_photo_that_cannot_be_opened_is_not_reported_as_unedited() {
    let root = TempRoot::new("develop-source");
    let missing = root.join("gone.jpg").to_string_lossy().into_owned();
    save(&root, &missing, brighter());

    assert_eq!(source(&root, no_cache()).lookup(&missing), EditAnswer::Unreadable);
}

#[cfg(windows)]
#[test]
fn an_edits_file_held_by_another_process_is_read_on_the_next_lookup() {
    use std::os::windows::fs::OpenOptionsExt;

    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    let source = source(&root, no_cache());
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(root.join("edits.json"))
        .expect("hold the file");

    assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
    drop(held);

    assert_eq!(source.lookup(&path), brighter_tone());
}

// ---- edit mode (E4) ----

#[test]
fn open_of_an_unedited_photo_gives_the_neutral_recipe_and_creates_no_file() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");

    let handle = source(&root, no_cache()).open(&path).expect("open");

    assert_eq!(handle.recipe, EditRecipe::default());
    assert_eq!(
        handle.fingerprint,
        identify(&mut Cursor::new(BYTES)).expect("identity").fingerprint
    );
    assert!(!root.join("edits.json").exists());
}

#[test]
fn a_saved_handle_opens_again_with_its_crop_and_a_neutral_one_removes_the_entry() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let source = source(&root, no_cache());
    let mut handle = source.open(&path).expect("open");
    handle.recipe = EditRecipe {
        crop: Some(half()),
        ..brighter()
    };

    source.save(&path, &handle).expect("save");
    assert_eq!(source.open(&path).expect("open again"), handle);

    handle.recipe = EditRecipe::default();
    source.save(&path, &handle).expect("save neutral");
    assert!(store(&root).load().expect("load").entry(&path).is_none());
}

#[test]
fn a_damaged_file_refuses_edit_mode_and_stays_as_it_is() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    std::fs::write(root.join("edits.json"), b"not json").expect("write");

    assert!(source(&root, no_cache()).open(&path).is_err());

    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), b"not json");
}

#[test]
fn a_save_for_a_picture_that_was_replaced_is_refused() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    let source = source(&root, no_cache());
    let handle = source.open(&path).expect("open");
    let stored = std::fs::read(root.join("edits.json")).expect("read");
    std::fs::write(&path, b"another picture at the same path").expect("replace");

    let error = source.save(&path, &handle).expect_err("refused");

    assert!(is_photo_changed(&error), "{error}");
    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), stored);
}

#[test]
fn a_save_for_a_photo_that_is_gone_is_kept() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let source = source(&root, no_cache());
    let mut handle = source.open(&path).expect("open");
    handle.recipe = brighter();
    std::fs::remove_file(&path).expect("remove");

    source.save(&path, &handle).expect("save");

    let book = store(&root).load().expect("load");
    assert_eq!(book.entry(&path).map(|entry| entry.recipe.clone()), Some(brighter()));
}

#[test]
fn open_reads_the_file_and_not_the_bytes_in_ram() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let stale: SourceBytes = Arc::from(&b"the picture that was there before"[..]);
    let source = source(&root, Box::new(move |_photo: &str| Some(Arc::clone(&stale))));

    let handle = source.open(&path).expect("open");

    assert_eq!(
        handle.fingerprint,
        identify(&mut Cursor::new(BYTES)).expect("identity").fingerprint
    );
}

// ---- the injected SHA-256 --------------------------------------------------------------------------------------------

/// Starts a computation whose digest cannot be had.
struct FailingSha256;

struct FailingStream;

impl Sha256Provider for FailingSha256 {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        Ok(Box::new(FailingStream))
    }
}

impl Sha256Stream for FailingStream {
    fn update(&mut self, _data: &[u8]) -> io::Result<()> {
        Ok(())
    }

    fn finish(self: Box<Self>) -> io::Result<[u8; 32]> {
        Err(io::Error::other("no digest"))
    }
}

/// The portable implementation, counting its computations.
#[derive(Default)]
struct CountingSha256(AtomicUsize);

impl Sha256Provider for CountingSha256 {
    fn start(&self) -> io::Result<Box<dyn Sha256Stream>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        PortableSha256Provider.start()
    }
}

#[test]
fn a_hash_that_fails_gives_no_answer_and_writes_nothing() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    let stored = std::fs::read(root.join("edits.json")).expect("read");
    let source = source(&root, no_cache()).with_sha256(Arc::new(FailingSha256));
    let handle = EditHandle {
        recipe: EditRecipe::default(),
        fingerprint: identify(&mut Cursor::new(BYTES)).expect("identity").fingerprint,
    };

    assert_eq!(source.lookup(&path), EditAnswer::Unreadable);
    // The lookup of bytes already in RAM hashes with the same provider.
    let bytes: SourceBytes = Arc::from(BYTES);
    let in_ram = self::source(&root, Box::new(move |_photo: &str| Some(Arc::clone(&bytes))))
        .with_sha256(Arc::new(FailingSha256));
    assert_eq!(in_ram.lookup(&path), EditAnswer::Unreadable);
    assert!(source.open(&path).is_err());
    let error = source.save(&path, &handle).expect_err("refused");
    assert!(!is_photo_changed(&error), "{error}");
    assert!(source.identity(&path).is_err());

    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), stored);
}

#[test]
fn open_save_and_identity_each_hash_the_photo_once_with_the_given_provider() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let counting = Arc::new(CountingSha256::default());
    let source = source(&root, no_cache()).with_sha256(Arc::clone(&counting) as Arc<dyn Sha256Provider>);
    let count = || counting.0.swap(0, Ordering::SeqCst);

    // Without an entry, and then with one.
    let mut handle = source.open(&path).expect("open");
    assert_eq!(count(), 1);
    handle.recipe = brighter();
    source.save(&path, &handle).expect("save");
    assert_eq!(count(), 1);
    assert_eq!(source.open(&path).expect("open again"), handle);
    assert_eq!(count(), 1);
    source.identity(&path).expect("identity");
    assert_eq!(count(), 1);
}
