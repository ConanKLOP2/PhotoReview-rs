//! Rust-only (Lightroom E3): `StoreEditSource` over a real `edits.json` under a `TempRoot`, and the CPU renderer.

use std::io::{self, Cursor, Read};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use pr_app::coordinators::develop::{
    CachedBytes, EditAnswer, EditHandle, EditLook, EditSource, LOCALS_LOST, NOISE_PICTURE_GONE, StoreEditSource,
    is_noise_picture_gone, is_photo_changed, render_platform_image,
};
use pr_app::coordinators::export::{
    ExportFailure, ExportOptions, ExportRequest, ExportStage, Exported, JpegExporter, VersionExportJob, run_export,
    run_version_export, saved_edit,
};
use pr_app::coordinators::zoom_detail::same_platform_image;
use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::{Blob, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{Locals, Mask, MaskTone, Picture, PictureOrigin, Point, Removal, RemovalMade, Shape};
use pr_core::edit::local_store::{LocalStore, LocalsKey};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{AiNoise, CropRecipe, DevelopTone, EditRecipe, RawRecipe};
use pr_core::edit::store::{EditFailure, EditStore, EditTarget, LocalsChange, identify};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::session::sha256_stream::{PortableSha256Provider, Sha256Provider, Sha256Stream};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{PlatformImage, SourceBytes};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::render_look;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_test_support::{FakeFileSystem, HookFileSystem, PathHook, TempRoot};

use crate::camera_profile_vm::profile_file;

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
    std::fs::write(&file, text.replace(r#""highlights": 5"#, r#""process": 11"#)).expect("write");
    let source = source(&root, no_cache());

    assert_eq!(source.lookup(&path), EditAnswer::Unloadable);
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

// ---- local adjustments ----

fn masked() -> EditRecipe {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    };
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..brighter()
    }
}

/// Saves `masked()` for the photo and returns the path of the file of its masks.
fn save_masked(root: &TempRoot, path: &str) -> std::path::PathBuf {
    let source = source(root, no_cache());
    let mut handle = source.open(path).expect("open");
    handle.recipe = masked();
    source.save(path, &handle).expect("save");
    let mut files = std::fs::read_dir(root.join("edit-locals")).expect("folder");
    let file = files.next().expect("one file").expect("entry").path();
    assert!(files.next().is_none());
    file
}

#[test]
fn masks_are_saved_in_their_file_and_shown_opened_and_exported_with_the_photo() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");

    let file = save_masked(&root, &path);

    let text = std::fs::read_to_string(root.join("edits.json")).expect("read");
    let name = file.file_stem().expect("name").to_string_lossy().into_owned();
    assert!(text.contains(&name), "{text}");
    let look = EditLook::of(&masked());
    assert!(look.locals.is_some());
    let source = source(&root, no_cache());
    assert_eq!(source.lookup(&path), EditAnswer::Edit(look.clone()));
    assert_eq!(saved_edit(Some(&source), &path), Ok(look));
    assert_eq!(source.open(&path).expect("open").recipe, masked());
}

#[test]
fn the_masks_a_cell_loaded_are_freed_with_its_answer() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save_masked(&root, &path);
    let source = source(&root, no_cache());

    let answer = source.lookup_cell(&path);
    let EditAnswer::Edit(look) = &answer else {
        panic!("no edit: {answer:?}");
    };
    let locals = Arc::downgrade(look.locals.as_ref().expect("masks"));
    drop(answer);

    assert!(locals.upgrade().is_none());
}

/// Sets the write time of `file` to 31 days ago.
fn age(file: &Path) {
    let then = SystemTime::now()
        .checked_sub(Duration::from_secs(31 * 86_400))
        .expect("a time");
    let file = std::fs::File::options().write(true).open(file).expect("open");
    file.set_modified(then).expect("set the write time");
}

#[test]
fn an_old_file_of_masks_that_nothing_names_is_removed_once_a_session() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let file = save_masked(&root, &path);
    let kept = std::fs::read(&file).expect("read");
    let source = source(&root, no_cache());
    let mut handle = source.open(&path).expect("open");
    handle.recipe.locals = None;
    source.save(&path, &handle).expect("save");
    age(&file);

    source.remove_unused_locals();
    assert!(!file.exists());

    std::fs::write(&file, kept).expect("write it again");
    age(&file);
    source.remove_unused_locals();
    assert!(file.exists(), "only the first call removes");
}

#[test]
fn a_file_of_masks_removed_before_the_save_names_it_is_written_again() {
    let root = TempRoot::new("develop-source");
    let disk = Arc::new(FakeFileSystem::new());
    let photo = root.join("a.jpg");
    disk.add_file(&photo, BYTES);
    let photo = photo.to_string_lossy().into_owned();
    let files = Arc::new(HookFileSystem::new(Arc::clone(&disk)));
    let identity = identify(&mut Cursor::new(BYTES)).expect("identity");
    EditStore::new(Arc::clone(&files) as Arc<dyn FileSystem>, root.join("edits.json"))
        .save(&photo, identity.fingerprint, &brighter())
        .expect("an edits file to read");
    let text = masked().locals.expect("masks").encode().expect("encode");
    let file = LocalStore::new(Arc::clone(&files) as Arc<dyn FileSystem>, root.join("edit-locals"))
        .path(LocalsKey::of(text.as_bytes()));
    let source = StoreEditSource::new(
        Arc::clone(&files) as Arc<dyn FileSystem>,
        root.join("edits.json"),
        no_cache(),
    );
    let mut handle = source.open(&photo).expect("open");
    handle.recipe = masked();

    // As another window would: the file goes when the save reads `edits.json`, after it was put.
    let removed = Arc::new(AtomicUsize::new(0));
    let (count, other, gone) = (Arc::clone(&removed), Arc::clone(&disk), file.clone());
    let hook: PathHook = Arc::new(move |path: &Path| {
        if path.ends_with("edits.json") && other.file_exists(&gone) {
            other.delete(&gone).expect("remove");
            count.fetch_add(1, Ordering::SeqCst);
        }
        None
    });
    files.set_open_read_hook(Some(hook));
    source.save(&photo, &handle).expect("save");
    files.set_open_read_hook(None);

    assert!(removed.load(Ordering::SeqCst) > 0);
    assert!(disk.file_exists(&file));
    assert_eq!(source.open(&photo).expect("open").recipe, masked());
}

#[test]
fn a_missing_file_of_masks_fails_the_export_is_remembered_and_is_read_again_to_edit() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let file = save_masked(&root, &path);
    let kept = std::fs::read(&file).expect("read");
    std::fs::remove_file(&file).expect("remove");
    let source = source(&root, no_cache());

    assert_eq!(source.lookup(&path), EditAnswer::Unloadable);
    assert_eq!(saved_edit(Some(&source), &path), Err(ExportFailure::EditUnreadable));
    assert_eq!(source.open(&path), Err(LOCALS_LOST.to_owned()));

    std::fs::write(&file, kept).expect("restore");
    source.reset();
    assert_eq!(source.lookup(&path), EditAnswer::Unloadable, "not read at each showing");
    assert_eq!(source.open(&path).expect("open").recipe, masked());
    assert_eq!(source.lookup(&path), EditAnswer::Edit(EditLook::of(&masked())));
}

#[test]
fn dropping_lost_masks_keeps_the_other_values_and_leaves_present_masks_alone() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let file = save_masked(&root, &path);
    let source = source(&root, no_cache());
    let before = std::fs::read_to_string(root.join("edits.json")).expect("read");

    source.drop_locals(&path).expect("drop");
    assert_eq!(std::fs::read_to_string(root.join("edits.json")).expect("read"), before);

    std::fs::remove_file(&file).expect("remove");
    source.drop_locals(&path).expect("drop");

    assert_eq!(source.lookup(&path), brighter_tone());
    assert_eq!(source.open(&path).expect("open").recipe, brighter());
}

#[test]
fn a_save_removes_only_the_masks_this_source_gave_to_edit_mode() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    let first = source(&root, no_cache());
    let mut stale = first.open(&path).expect("open");
    // Stored by another window after this one read the photo.
    save_masked(&root, &path);

    stale.recipe.exposure = 10;
    first.save(&path, &stale).expect("save");

    let other = source(&root, no_cache());
    let mut handle = other.open(&path).expect("open");
    assert_eq!(handle.recipe.locals, masked().locals);
    assert_eq!(handle.recipe.exposure, 10);
    handle.recipe.locals = None;
    other.save(&path, &handle).expect("save");
    assert_eq!(other.open(&path).expect("open").recipe.locals, None);
}

#[test]
fn a_save_after_a_rename_still_removes_the_masks_edit_mode_was_given() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save_masked(&root, &path);
    let first = source(&root, no_cache());
    let mut handle = first.open(&path).expect("open");
    let renamed = root.join("b.jpg").to_string_lossy().into_owned();
    std::fs::rename(&path, &renamed).expect("rename");
    let mut renames = PathKeyMap::new();
    renames.insert(path, renamed.clone());
    first.retarget(&renames);
    // Gives the new name its own entry, masks included.
    assert_eq!(first.lookup(&renamed), EditAnswer::Edit(EditLook::of(&masked())));

    handle.recipe.locals = None;
    first.save(&renamed, &handle).expect("save");

    assert_eq!(
        source(&root, no_cache()).open(&renamed).expect("open").recipe,
        brighter()
    );
}

#[test]
fn a_file_of_masks_that_cannot_be_written_leaves_the_edit_as_it_was() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    // A file where the folder belongs.
    std::fs::write(root.join("edit-locals"), b"in the way").expect("write");
    let before = std::fs::read_to_string(root.join("edits.json")).expect("read");
    let source = source(&root, no_cache());
    let mut handle = source.open(&path).expect("open");
    handle.recipe = masked();

    assert!(source.save(&path, &handle).is_err());

    assert_eq!(std::fs::read_to_string(root.join("edits.json")).expect("read"), before);
}

#[test]
fn values_for_many_photos_keep_the_masks_and_skip_a_photo_that_lost_them() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let file = save_masked(&root, &path);
    let targets = [EditTarget {
        path: path.clone(),
        identity: identify(&mut Cursor::new(BYTES)).expect("identity"),
    }];
    let values = PresetValues {
        exposure: 30,
        ..PresetValues::default()
    };

    let batch = source(&root, no_cache())
        .update_many(&targets, &|_, before| Some(values.apply_to(before)))
        .expect("update");
    assert_eq!(batch.updates.len(), 1);
    assert_eq!(batch.updates[0].after.locals, masked().locals);
    assert_eq!(batch.updates[0].after.exposure, 30);

    std::fs::remove_file(&file).expect("remove");
    let before = std::fs::read_to_string(root.join("edits.json")).expect("read");
    let batch = source(&root, no_cache())
        .update_many(&targets, &|_, before| {
            Some(EditRecipe {
                exposure: 60,
                ..before.clone()
            })
        })
        .expect("update");

    assert!(batch.updates.is_empty());
    assert_eq!(batch.failed, [(path, EditFailure::Unreadable)]);
    assert_eq!(std::fs::read_to_string(root.join("edits.json")).expect("read"), before);
}

#[test]
fn the_masks_of_a_version_are_stored_loaded_and_written_again() {
    let root = TempRoot::new("develop-source");
    let locals = masked().locals.expect("masks");
    let source = source(&root, no_cache());

    let key = source.store_locals(&locals).expect("store");

    let file = LocalStore::new(Arc::new(PhysicalFileSystem), root.join("edit-locals")).path(key);
    assert!(file.exists());
    assert_eq!(source.load_locals(key), Ok(Arc::clone(&locals)));
    std::fs::remove_file(&file).expect("remove");
    // Read from the file, not from what this session held.
    assert_eq!(source.load_locals(key), Err(LOCALS_LOST.to_owned()));
    source.restore_locals(key, &locals).expect("restore");
    assert_eq!(source.load_locals(key), Ok(locals));
}

/// Writes nothing and reports success.
struct NoExporter;

impl JpegExporter for NoExporter {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Ok(Exported {
            path: std::path::PathBuf::from("a.jpg"),
            width: 1,
            height: 1,
            bytes: 1,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

/// A TIFF with an edit and two versions, which another program then writes again. With `reset` the edit is taken back
/// first, so only the versions are left.
fn rewritten_tiff(root: &TempRoot, reset: bool) -> String {
    let path = root.join("a.tif");
    std::fs::write(&path, b"II*\0 the first writing").expect("write the photo");
    let identity = identify(&mut Cursor::new(b"II*\0 the first writing")).expect("identity");
    let path = path.to_string_lossy().into_owned();
    let store = store(root);
    store.save(&path, identity.fingerprint, &brighter()).expect("save");
    for name in ["one", "two"] {
        store
            .add_version(&path, identity.fingerprint, name, &brighter())
            .expect("add");
    }
    if reset {
        store
            .save(&path, identity.fingerprint, &EditRecipe::default())
            .expect("reset");
    }
    std::fs::write(&path, b"II*\0 written again by another program").expect("rewrite the photo");
    path
}

fn names(root: &TempRoot, path: &str, handle: &EditHandle) -> Vec<String> {
    let versions = store(root).versions(path, handle.fingerprint).expect("list");
    versions.into_iter().map(|version| version.name).collect()
}

#[test]
fn a_rewritten_tiff_opens_with_its_versions_and_exports_each_one() {
    let root = TempRoot::new("develop-source");
    let path = rewritten_tiff(&root, false);
    let source = source(&root, no_cache());

    let handle = source.open(&path).expect("open");

    assert_eq!(handle.recipe, brighter());
    assert_eq!(names(&root, &path, &handle), ["one", "two"]);
    let job = VersionExportJob {
        source: path,
        picture: handle.fingerprint,
        only: None,
        unsaved: None,
        options: ExportOptions::default(),
    };
    let results = run_version_export(
        &NoExporter,
        &store(&root),
        Some(&source),
        job,
        &CancelToken::new(),
        &|_| {},
    );
    assert_eq!(results.len(), 3, "the current edit and two versions");
    assert!(results.iter().all(|file| file.result.is_ok()), "{results:?}");
}

#[test]
fn a_rewritten_tiff_whose_edit_was_reset_opens_with_its_versions() {
    let root = TempRoot::new("develop-source");
    let path = rewritten_tiff(&root, true);
    let source = source(&root, no_cache());

    let handle = source.open(&path).expect("open");

    assert_eq!(handle.recipe, EditRecipe::default());
    assert_eq!(names(&root, &path, &handle), ["one", "two"]);
}

#[test]
fn a_paste_on_a_rewritten_tiff_keeps_its_versions() {
    for reset in [false, true] {
        paste_on_a_rewritten_tiff(reset);
    }
}

fn paste_on_a_rewritten_tiff(reset: bool) {
    let root = TempRoot::new("develop-source");
    let path = rewritten_tiff(&root, reset);
    let source = source(&root, no_cache());
    let target = EditTarget {
        identity: source.identity(&path).expect("identity"),
        path: path.clone(),
    };

    let batch = source
        .update_many(&[target], &|_, before| {
            Some(EditRecipe {
                exposure: 20,
                ..before.clone()
            })
        })
        .expect("paste");

    assert_eq!(batch.updates.len(), 1);
    let handle = source.open(&path).expect("open");
    assert_eq!(handle.recipe.exposure, 20);
    assert_eq!(names(&root, &path, &handle), ["one", "two"]);
}

#[test]
fn a_mask_picture_is_saved_beside_the_edits_and_a_photo_whose_picture_is_gone_is_not_edited() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let blob = Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width: 1,
            height: 1,
            source_width: 2,
            source_height: 2,
        },
        pixels: vec![255],
    };
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), root.join("edit-blobs"));
    let key = blobs.put(&blob).expect("key");
    std::fs::remove_file(blobs.path(key)).expect("not stored yet");
    let mut recipe = masked();
    let locals = Arc::make_mut(recipe.locals.as_mut().expect("masks"));
    Arc::make_mut(&mut locals.masks[0]).shape = Shape::Picture(Picture {
        key,
        origin: PictureOrigin::Subject,
        model: "m".to_owned(),
        version: "1".to_owned(),
        frame: (2, 2),
        pixels: Some(Arc::new(blob.clone())),
    });
    let first = source(&root, no_cache());
    let mut handle = first.open(&path).expect("open");
    handle.recipe = recipe.clone();
    first.save(&path, &handle).expect("save");
    assert!(blobs.exists(key));

    let opened = source(&root, no_cache()).open(&path).expect("open").recipe;
    assert_eq!(opened, recipe);
    let loaded = opened.locals.as_deref().and_then(|locals| locals.blobs().next());
    assert_eq!(loaded, Some((BlobKind::Mask, key, Some(&blob))));

    std::fs::remove_file(blobs.path(key)).expect("remove");
    let later = source(&root, no_cache());
    assert_eq!(later.open(&path), Err(LOCALS_LOST.to_owned()));
    assert_eq!(later.lookup(&path), EditAnswer::Unloadable);
}

// ---- the budget of the loaded pictures ----

/// The bytes of each mask picture of [`masked_photo`].
const PICTURE: usize = 100;

/// A photo of its own content with a mask picture of [`PICTURE`] bytes.
fn masked_photo(root: &TempRoot, index: u8) -> String {
    let path = root.join(format!("{index}.jpg"));
    std::fs::write(&path, [BYTES, &[index]].concat()).expect("write the photo");
    let path = path.to_string_lossy().into_owned();
    let blob = Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width: 100,
            height: 1,
            source_width: 100,
            source_height: 1,
        },
        pixels: vec![index; PICTURE],
    };
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), root.join("edit-blobs"));
    let key = blobs.put(&blob).expect("key");
    let mut recipe = masked();
    let locals = Arc::make_mut(recipe.locals.as_mut().expect("masks"));
    Arc::make_mut(&mut locals.masks[0]).shape = Shape::Picture(Picture {
        key,
        origin: PictureOrigin::Subject,
        model: "m".to_owned(),
        version: "1".to_owned(),
        frame: (100, 1),
        pixels: Some(Arc::new(blob)),
    });
    let writer = source(root, no_cache());
    let mut handle = writer.open(&path).expect("open");
    handle.recipe = recipe;
    writer.save(&path, &handle).expect("save");
    path
}

/// From now on only what is still kept can be shown.
fn remove_pictures(root: &TempRoot) {
    std::fs::remove_dir_all(root.join("edit-blobs")).expect("remove the pictures");
}

fn shown(source: &StoreEditSource, photo: &str) -> bool {
    matches!(source.lookup(photo), EditAnswer::Edit(_))
}

#[test]
fn many_photos_with_pictures_stay_under_the_budget() {
    let root = TempRoot::new("develop-budget");
    let photos: Vec<String> = (0..6).map(|index| masked_photo(&root, index)).collect();
    let source = source(&root, no_cache()).with_locals_limits(3 * PICTURE, 256);

    for (index, photo) in photos.iter().enumerate() {
        assert!(shown(&source, photo));
        let kept = (index + 1).min(3);
        assert_eq!(source.kept_locals(), (kept, kept * PICTURE));
    }

    // A quarter of the budget is less than one picture: the one asked for last stays.
    source.set_low_resource(true);
    assert_eq!(source.kept_locals(), (1, PICTURE));
    remove_pictures(&root);
    assert!(shown(&source, &photos[5]));
}

#[test]
fn the_least_recently_used_pictures_are_dropped_first() {
    let root = TempRoot::new("develop-budget");
    let [a, b, c] = [0, 1, 2].map(|index| masked_photo(&root, index));
    let source = source(&root, no_cache()).with_locals_limits(2 * PICTURE, 256);

    for photo in [&a, &b, &a, &c] {
        assert!(shown(&source, photo));
    }
    remove_pictures(&root);

    assert!(shown(&source, &a));
    assert!(shown(&source, &c));
    assert_eq!(source.lookup(&b), EditAnswer::Unloadable);
}

#[test]
fn dropped_local_adjustments_are_read_again_and_are_equal() {
    let root = TempRoot::new("develop-budget");
    let [a, b] = [0, 1].map(|index| masked_photo(&root, index));
    let source = source(&root, no_cache()).with_locals_limits(PICTURE, 256);

    let first = source.lookup(&a);
    assert!(matches!(first, EditAnswer::Edit(_)));
    assert!(shown(&source, &b));
    assert_eq!(source.kept_locals(), (1, PICTURE));

    assert_eq!(source.lookup(&a), first);
    assert_eq!(source.kept_locals(), (1, PICTURE));
}

#[test]
fn a_picture_larger_than_the_budget_is_kept_while_it_is_the_one_asked_for() {
    let root = TempRoot::new("develop-budget");
    let a = masked_photo(&root, 0);
    let source = source(&root, no_cache()).with_locals_limits(PICTURE / 2, 256);

    assert!(shown(&source, &a));
    assert_eq!(source.kept_locals(), (1, PICTURE));
    remove_pictures(&root);
    assert!(shown(&source, &a));
}

#[test]
fn local_adjustments_without_pictures_have_a_count_limit() {
    let root = TempRoot::new("develop-budget");
    let source = source(&root, no_cache()).with_locals_limits(PICTURE, 2);

    for exposure in [-10, -20, -30] {
        let mut recipe = masked();
        let locals = Arc::make_mut(recipe.locals.as_mut().expect("masks"));
        Arc::make_mut(&mut locals.masks[0]).tone.exposure = exposure;
        source
            .store_locals(recipe.locals.as_ref().expect("masks"))
            .expect("store");
    }

    assert_eq!(source.kept_locals(), (2, 0));
}

#[test]
fn a_write_of_many_photos_leaves_none_of_their_pictures_in_the_source() {
    let root = TempRoot::new("develop-budget");
    let photos: Vec<String> = (0..3).map(|index| masked_photo(&root, index)).collect();
    let source = source(&root, no_cache());
    let targets: Vec<EditTarget> = photos
        .iter()
        .map(|path| EditTarget {
            identity: source.identity(path).expect("identity"),
            path: path.clone(),
        })
        .collect();

    let batch = source
        .update_many(&targets, &|_, before| {
            Some(EditRecipe {
                exposure: 30,
                ..before.clone()
            })
        })
        .expect("write");

    assert_eq!(source.kept_locals(), (0, 0));
    assert_eq!(batch.updates.len(), 3);
    for update in &batch.updates {
        let locals = update.after.locals.as_deref().expect("masks");
        assert!(locals.blobs().all(|(_, _, pixels)| pixels.is_some()));
    }
}

#[test]
fn a_picture_that_cannot_be_read_for_now_is_not_remembered() {
    let root = TempRoot::new("develop-budget");
    let disk = Arc::new(FakeFileSystem::new());
    let photo = root.join("a.jpg");
    disk.add_file(&photo, BYTES);
    let photo = photo.to_string_lossy().into_owned();
    let files = Arc::new(HookFileSystem::new(disk));
    let source = StoreEditSource::new(
        Arc::clone(&files) as Arc<dyn FileSystem>,
        root.join("edits.json"),
        no_cache(),
    );
    let identity = identify(&mut Cursor::new(BYTES)).expect("identity");
    EditStore::new(Arc::clone(&files) as Arc<dyn FileSystem>, root.join("edits.json"))
        .save(&photo, identity.fingerprint, &brighter())
        .expect("an edits file to read");
    let blob = Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width: 1,
            height: 1,
            source_width: 1,
            source_height: 1,
        },
        pixels: vec![255],
    };
    let key = BlobStore::new(Arc::clone(&files) as Arc<dyn FileSystem>, root.join("edit-blobs"))
        .put(&blob)
        .expect("put");
    let mut recipe = masked();
    let locals = Arc::make_mut(recipe.locals.as_mut().expect("masks"));
    Arc::make_mut(&mut locals.masks[0]).shape = Shape::Picture(Picture {
        key,
        origin: PictureOrigin::Sky,
        model: "m".to_owned(),
        version: "1".to_owned(),
        frame: (1, 1),
        pixels: Some(Arc::new(blob)),
    });
    let mut handle = source.open(&photo).expect("open");
    handle.recipe = recipe;
    source.save(&photo, &handle).expect("save");
    // What the save kept is dropped, so that the next lookup reads the files.
    let source = source.with_locals_limits(PICTURE, 256);

    let hook: PathHook = Arc::new(|path: &Path| {
        let picture = path.extension().is_some_and(|extension| extension == "blob");
        picture.then(|| io::Error::from(io::ErrorKind::PermissionDenied))
    });
    files.set_open_read_hook(Some(hook));
    assert_eq!(source.lookup(&photo), EditAnswer::Unloadable);
    assert_eq!(source.kept_locals(), (0, 0));
    files.set_open_read_hook(None);

    assert!(shown(&source, &photo));
}

// ---- pictures that belong to one photo ----

#[test]
fn a_patch_of_another_picture_is_kept_but_neither_drawn_nor_exported() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let patch = Blob {
        kind: BlobKind::Patch,
        shape: BlobShape {
            width: 2,
            height: 2,
            source_width: 4,
            source_height: 4,
        },
        pixels: vec![255; 16],
    };
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), root.join("edit-blobs"));
    let key = blobs.put(&patch).expect("key");
    let removal = Removal {
        on: true,
        strokes: Vec::new(),
        patch: key,
        pixels: Some(Arc::new(patch)),
        area: (Point { x: 0, y: 0 }, Point { x: 50_000, y: 50_000 }),
        opacity: 100,
        feather: 0,
        raw: RawRecipe::default(),
        made: RemovalMade {
            of: Some(identify(&mut Cursor::new(BYTES)).expect("identity").fingerprint),
            noise: None,
        },
    };
    let first = source(&root, no_cache());
    let mut handle = first.open(&path).expect("open");
    handle.recipe.locals = Some(Arc::new(Locals {
        removals: vec![Arc::new(removal)],
        ..Locals::default()
    }));
    first.save(&path, &handle).expect("save");
    let book = store(&root).load().expect("load");
    let locals = book.entry(&path).and_then(|entry| entry.locals).expect("a key");
    let version = store(&root)
        .add_version_with(
            &path,
            handle.fingerprint,
            "v",
            &EditRecipe::default(),
            LocalsChange::Set(locals),
            &|| Ok(()),
        )
        .expect("add");
    let drawn = |recipe: &EditRecipe| {
        let locals = recipe.locals.as_ref().expect("locals");
        assert_eq!(locals.removals.len(), 1);
        locals.removals[0].pixels.is_some()
    };
    assert!(drawn(&source(&root, no_cache()).open(&path).expect("open").recipe));

    std::fs::write(&path, b"another scene of the same camera at the same path").expect("replace");
    let later = source(&root, no_cache());
    let EditAnswer::Edit(look) = later.lookup(&path) else {
        panic!("the edit is kept");
    };
    assert!(look.removals()[0].pixels.is_none());
    let exported = run_export(
        &NoExporter,
        Some(&later),
        None,
        path.clone(),
        ExportOptions::default(),
        1,
        &CancelToken::new(),
        &|_| {},
    );
    assert_eq!(exported.map(drop), Err(ExportFailure::RemovalStale));

    // A save keeps it, and it stays a patch of the first picture.
    let mut handle = later.open(&path).expect("open");
    assert!(!drawn(&handle.recipe));
    let job = VersionExportJob {
        source: path.clone(),
        picture: handle.fingerprint,
        only: Some(version),
        unsaved: None,
        options: ExportOptions::default(),
    };
    let results = run_version_export(
        &NoExporter,
        &store(&root),
        Some(&later),
        job,
        &CancelToken::new(),
        &|_| {},
    );
    assert!(
        matches!(&results[..], [file] if matches!(file.result, Err(ExportFailure::RemovalStale))),
        "{results:?}"
    );
    handle.recipe.exposure = 30;
    later.save(&path, &handle).expect("save");
    assert!(!drawn(&source(&root, no_cache()).open(&path).expect("open").recipe));

    std::fs::write(&path, BYTES).expect("put the picture back");
    assert!(drawn(&source(&root, no_cache()).open(&path).expect("open").recipe));
}

#[test]
fn a_denoised_picture_that_is_gone_is_not_named_again_and_a_dropped_one_is_renewed() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), root.join("edit-blobs"));
    let put = || {
        let shape = BlobShape {
            width: 1,
            height: 1,
            source_width: 1,
            source_height: 1,
        };
        blobs.put_base(shape, 4, &mut &b"data"[..]).expect("base")
    };
    let key = put();
    let noisy = EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ai_noise: Some(Arc::new(AiNoise {
            base: key,
            model: "m".to_owned(),
            version: "1".to_owned(),
            strength: 60,
        })),
        ..EditRecipe::default()
    };
    let source = source(&root, no_cache());
    let mut handle = source.open(&path).expect("open");
    handle.recipe = noisy.clone();
    std::fs::remove_file(blobs.path(key)).expect("remove");

    let refused = source.save(&path, &handle).expect_err("nothing to name");
    assert!(is_noise_picture_gone(&refused), "{refused}");
    assert_eq!(refused.to_string(), NOISE_PICTURE_GONE);
    assert!(store(&root).load().expect("load").entry(&path).is_none());

    put();
    source.save(&path, &handle).expect("save");
    // Named already: the other values are still saved without the file.
    std::fs::remove_file(blobs.path(key)).expect("remove");
    handle.recipe.exposure = 10;
    source.save(&path, &handle).expect("save");

    put();
    age(&blobs.path(key));
    handle.recipe.ai_noise = None;
    source.save(&path, &handle).expect("save");
    let written = std::fs::metadata(blobs.path(key))
        .and_then(|file| file.modified())
        .expect("a write time");
    let age_now = SystemTime::now().duration_since(written).unwrap_or_default();
    assert!(age_now < Duration::from_secs(86_400), "{age_now:?}");

    std::fs::remove_file(blobs.path(key)).expect("remove");
    handle.recipe = noisy;
    source
        .save(&path, &handle)
        .expect_err("an undo cannot bring the reference back");
}

#[test]
fn a_read_only_source_shows_a_copied_photo_without_giving_it_an_entry() {
    let root = TempRoot::new("develop-source");
    let edited = photo(&root, "a.jpg");
    save(&root, &edited, brighter());
    let copy = photo(&root, "copy.jpg");
    let before = std::fs::read(root.join("edits.json")).expect("read");

    assert_eq!(source(&root, no_cache()).read_only().lookup(&copy), brighter_tone());

    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), before);
    // The same lookup of a source that may write gives the copy its entry.
    assert_eq!(source(&root, no_cache()).lookup(&copy), brighter_tone());
    assert_ne!(std::fs::read(root.join("edits.json")).expect("read"), before);
}

#[test]
fn a_read_only_source_does_not_show_a_photo_whose_copies_disagree_as_unedited() {
    let root = TempRoot::new("develop-source");
    let first = photo(&root, "a.jpg");
    let second = photo(&root, "b.jpg");
    save(&root, &first, brighter());
    let other = EditRecipe {
        exposure: -100,
        ..EditRecipe::default()
    };
    save(&root, &second, other);
    let third = photo(&root, "c.jpg");

    assert_eq!(
        source(&root, no_cache()).read_only().lookup(&third),
        EditAnswer::Unloadable
    );
    assert_eq!(source(&root, no_cache()).lookup(&third), EditAnswer::Unchanged);
}

#[test]
fn a_read_only_source_refuses_every_write() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    save(&root, &path, brighter());
    let before = std::fs::read(root.join("edits.json")).expect("read");
    let source = source(&root, no_cache()).read_only();
    let mut handle = source.open(&path).expect("open");
    handle.recipe.exposure = 50;
    let target = EditTarget {
        path: path.clone(),
        identity: source.identity(&path).expect("identity"),
    };
    let locals = Arc::new(Locals::default());
    let denied =
        |error: StoreError| matches!(&error, StoreError::Io(error) if error.kind() == io::ErrorKind::PermissionDenied);

    assert!(source.save(&path, &handle).is_err_and(denied));
    assert!(source.drop_locals(&path).is_err_and(denied));
    assert!(source.store_locals(&locals).is_err_and(denied));
    assert!(
        source
            .update_many(&[target], &|_, _| Some(EditRecipe::default()))
            .is_err_and(denied)
    );
    assert!(source.restore_locals(LocalsKey::of(b"a key"), &locals).is_err());
    source.remove_unused_locals();

    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), before);
    assert!(!root.join("edit-locals").exists());
}

#[test]
fn a_read_only_source_leaves_the_versions_of_a_rewritten_photo_where_they_are() {
    let root = TempRoot::new("develop-source");
    let path = rewritten_tiff(&root, false);
    let before = std::fs::read(root.join("edits.json")).expect("read");

    source(&root, no_cache()).read_only().open(&path).expect("open");

    assert_eq!(std::fs::read(root.join("edits.json")).expect("read"), before);
    // A source that may write moves them to the new writing.
    source(&root, no_cache()).open(&path).expect("open");
    assert_ne!(std::fs::read(root.join("edits.json")).expect("read"), before);
}

#[test]
fn a_read_only_source_removes_no_unused_file_of_masks() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let file = save_masked(&root, &path);
    let writable = source(&root, no_cache());
    let mut handle = writable.open(&path).expect("open");
    handle.recipe.locals = None;
    writable.save(&path, &handle).expect("save");
    age(&file);

    source(&root, no_cache()).read_only().remove_unused_locals();

    assert!(file.exists());
}

/// A saved photo and a copy of it, which has no entry yet.
fn saved_and_copied(root: &TempRoot) -> (String, Vec<u8>) {
    let edited = photo(root, "a.jpg");
    save(root, &edited, brighter());
    let copy = photo(root, "copy.jpg");
    (copy, edits_of(root))
}

fn edits_of(root: &TempRoot) -> Vec<u8> {
    std::fs::read(root.join("edits.json")).expect("edits.json")
}

#[test]
fn a_copy_found_by_a_cell_is_written_later_as_a_lookup_writes_it() {
    let root = TempRoot::new("develop-source");
    let (copy, before) = saved_and_copied(&root);
    let cells = source(&root, no_cache());

    assert_eq!(cells.lookup_cell(&copy), brighter_tone());
    cells.reset();
    assert_eq!(cells.lookup_cell(&copy), brighter_tone());
    assert_eq!(edits_of(&root), before);
    cells.reset();

    cells.store_copies();
    let stored = edits_of(&root);
    std::fs::write(root.join("edits.json"), &before).expect("as before");
    cells.store_copies();
    assert_eq!(edits_of(&root), before, "written once");

    assert_eq!(source(&root, no_cache()).lookup(&copy), brighter_tone());
    assert_eq!(edits_of(&root), stored);
    assert_ne!(stored, before);
}

#[test]
fn a_change_of_the_original_comes_after_the_copy_a_cell_found() {
    for neutral in [false, true] {
        let root = TempRoot::new("develop-source");
        let (copy, _) = saved_and_copied(&root);
        let cells = source(&root, no_cache());
        let original = root.join("a.jpg").to_string_lossy().into_owned();
        let mut handle = cells.open(&original).expect("the original");
        assert_eq!(cells.lookup_cell(&copy), brighter_tone());

        handle.recipe = if neutral {
            EditRecipe::default()
        } else {
            EditRecipe {
                exposure: -20,
                ..EditRecipe::default()
            }
        };
        cells.save(&original, &handle).expect("save");
        cells.store_copies();

        assert_eq!(
            cells.open(&copy).expect("the copy").recipe,
            brighter(),
            "neutral={neutral}"
        );
        assert_eq!(cells.open(&original).expect("the original").recipe, handle.recipe);
    }
}

#[test]
fn the_copies_found_by_cells_are_one_write() {
    let root = TempRoot::new("develop-source");
    let disk = Arc::new(FakeFileSystem::new());
    let [original, b, c, d] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg"].map(|name| {
        let path = root.join(name);
        disk.add_file(&path, BYTES);
        path.to_string_lossy().into_owned()
    });
    let files = Arc::new(HookFileSystem::new(disk));
    let store = EditStore::new(Arc::clone(&files) as Arc<dyn FileSystem>, root.join("edits.json"));
    let identity = identify(&mut Cursor::new(BYTES)).expect("identity");
    store.save(&original, identity.fingerprint, &brighter()).expect("save");
    let cells = StoreEditSource::new(
        Arc::clone(&files) as Arc<dyn FileSystem>,
        root.join("edits.json"),
        no_cache(),
    );
    for copy in [&b, &c, &d] {
        assert_eq!(cells.lookup_cell(copy), brighter_tone());
    }
    let writes = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&writes);
    let hook: PathHook = Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        None
    });
    files.set_write_hook(Some(hook));

    cells.store_copies();

    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let book = store.load().expect("load");
    for copy in [&b, &c, &d] {
        assert_eq!(book.entry(copy).map(|entry| entry.recipe.clone()), Some(brighter()));
    }
}

#[test]
fn a_read_only_source_keeps_no_copy_to_write() {
    let root = TempRoot::new("develop-source");
    let (copy, before) = saved_and_copied(&root);
    let cells = source(&root, no_cache()).read_only();

    assert_eq!(cells.lookup_cell(&copy), brighter_tone());
    cells.store_copies();

    assert_eq!(edits_of(&root), before);
}

#[test]
fn a_save_between_a_cell_lookup_and_the_write_of_its_copy_wins() {
    let darker = EditRecipe {
        exposure: -100,
        ..EditRecipe::default()
    };
    let darker_tone = EditAnswer::Edit(EditLook {
        tone: ToneRecipe {
            exposure: -100,
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    });
    for (recipe, answer) in [(darker, darker_tone), (EditRecipe::default(), EditAnswer::Unchanged)] {
        let root = TempRoot::new("develop-source");
        let (copy, _) = saved_and_copied(&root);
        let cells = source(&root, no_cache());
        assert_eq!(cells.lookup_cell(&copy), brighter_tone());

        save(&root, &copy, recipe);
        let saved = edits_of(&root);
        cells.store_copies();

        assert_eq!(edits_of(&root), saved);
        cells.reset();
        assert_eq!(cells.lookup_cell(&copy), answer);
    }
}

// ---- camera profiles ----

fn blobs_of(root: &TempRoot) -> BlobStore {
    BlobStore::new(Arc::new(PhysicalFileSystem), root.join("edit-blobs"))
}

#[test]
fn a_chosen_file_is_stored_only_when_it_is_a_profile() {
    let root = TempRoot::new("develop-source");
    let source = source(&root, no_cache());
    let junk = root.join("junk.dcp");
    std::fs::write(&junk, b"not a profile").expect("write");

    assert!(source.store_camera_profile(&junk).is_err());
    assert!(!root.join("edit-blobs").exists());

    let chosen = root.join("chosen.dcp");
    std::fs::write(&chosen, profile_file()).expect("write");
    let key = source.store_camera_profile(&chosen).expect("stored");
    assert_eq!(blobs_of(&root).get_profile(key).expect("read"), profile_file());
}

#[test]
fn a_dropped_profile_is_renewed_so_that_an_undo_finds_it() {
    let root = TempRoot::new("develop-source");
    let path = photo(&root, "a.jpg");
    let source = source(&root, no_cache());
    let chosen = root.join("chosen.dcp");
    std::fs::write(&chosen, profile_file()).expect("write");
    let key = source.store_camera_profile(&chosen).expect("stored");
    let mut handle = source.open(&path).expect("open");
    handle.recipe.raw = RawRecipe {
        source: 1,
        camera_profile: Some(key),
        ..RawRecipe::default()
    };
    source.save(&path, &handle).expect("save");
    let file = blobs_of(&root).path(key);
    age(&file);

    handle.recipe.raw.camera_profile = None;
    source.save(&path, &handle).expect("save without it");

    let written = std::fs::metadata(&file)
        .and_then(|data| data.modified())
        .expect("a time");
    let age_now = SystemTime::now().duration_since(written).unwrap_or_default();
    assert!(age_now < Duration::from_secs(86_400), "{age_now:?}");
}
