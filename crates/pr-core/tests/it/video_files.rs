//! Video files (Rust-only, no C# test to port): listing, which sidecar is theirs, how it travels with them and what an
//! Undo puts back into the list. Fake disk and fake Recycle Bin only (AGENTS.md).

use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::drag_drop::{DragDropInputKind, parse, parse_with_videos};
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::{CatalogEntry, VIDEO_EXTENSIONS, is_listed_media, is_supported_with, is_video_path};
use pr_core::file_actions::companions::{find_companions, would_own_base};
use pr_core::file_actions::journal::{OperationJournal, OperationJournalOptions};
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{FileActionRequest, FileActionResult};
use pr_core::file_actions::undo::{EnglishUndoTexts, UndoService};
use pr_core::metadata::{
    FolderSidecars, SidecarTarget, TargetRefusal, metadata_key, read_photo_sidecar, sidecar_target,
};
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::sync::CancelToken;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin};

const CLIP: &str = r"C:\shots\clip.mp4";
const CLIP_XMP: &str = r"C:\shots\clip.mp4.xmp";
const PHOTO: &str = r"C:\shots\clip.jpg";
const PHOTO_XMP: &str = r"C:\shots\clip.xmp";

fn disk(files: &[&str]) -> FakeFileSystem {
    let fs = FakeFileSystem::new();
    fs.add_dir(r"C:\shots");
    for file in files {
        fs.add_file(file, file.as_bytes());
    }
    fs
}

fn carried(fs: &FakeFileSystem, photo: &str) -> Vec<String> {
    let found = find_companions(fs, photo).expect("the folder can be listed");
    assert!(found.unresolved.is_empty(), "{:?}", found.unresolved);
    assert_eq!(found.left_behind().count(), 0, "{photo}");
    found.companions.into_iter().map(|companion| companion.path).collect()
}

#[test]
fn videos_are_listed_only_when_switched_on_and_are_never_images() {
    for ext in VIDEO_EXTENSIONS {
        for name in [format!("clip{ext}"), format!("clip{}", ext.to_uppercase())] {
            assert!(is_video_path(&name), "{name}");
            assert!(!is_supported_with(&name, true, true), "{name}");
            assert!(!is_listed_media(&name, true, true, false), "{name}");
            assert!(is_listed_media(&name, false, false, true), "{name}");
        }
    }
    assert_eq!(VIDEO_EXTENSIONS.len(), 9);
    assert!(!is_video_path("clip.mp4.jpg"));
    assert!(!is_video_path("mp4"));
    assert!(is_listed_media("a.jpg", false, false, false));
    assert!(!is_listed_media("a.cr2", false, false, true));
}

#[test]
fn a_dropped_video_is_opened_only_when_videos_are_on() {
    let fs = disk(&[CLIP]);
    let dropped = [CLIP.to_owned()];

    let off = parse(Some(&dropped), true, true, &fs);
    let on = parse_with_videos(Some(&dropped), true, true, true, &fs);

    assert_eq!(off.kind, DragDropInputKind::Invalid);
    assert_eq!(on.kind, DragDropInputKind::Image);
    assert!(on.initial_image_path.is_some_and(|path| is_video_path(&path)));
}

#[test]
fn a_video_shows_and_carries_nothing_of_the_photo_with_its_base_name() {
    let video = r"C:\shots\IMG_1.mov";
    let own = r"C:\shots\IMG_1.mov.xmp";
    let base = [
        r"C:\shots\IMG_1.jpg",
        video,
        r"C:\shots\IMG_1.xmp",
        r"C:\shots\IMG_1.acr",
    ];
    for raw in [None, Some(r"C:\shots\IMG_1.cr2"), Some(r"C:\shots\IMG_1.pef")] {
        let fs = disk(&base);
        if let Some(raw) = raw {
            fs.add_file(raw, b"raw");
        }
        assert!(carried(&fs, video).is_empty(), "{raw:?}");
        assert_eq!(read_photo_sidecar(&fs, video).unwrap(), None, "{raw:?}");

        fs.add_file(own, b"marks");
        assert_eq!(carried(&fs, video), [own], "{raw:?}");
        assert_eq!(read_photo_sidecar(&fs, video).unwrap(), Some(b"marks".to_vec()));
        assert_eq!(
            sidecar_target(&fs, video).unwrap(),
            Ok(SidecarTarget {
                image: video.into(),
                sidecar: own.into(),
            })
        );
    }

    let listed = FolderSidecars::new(["IMG_1.jpg", "IMG_1.mov", "IMG_1.xmp", "IMG_1.cr2"]);
    assert_eq!(listed.sidecar_of("IMG_1.mov"), None);
    assert_eq!(listed.sidecar_of("IMG_1.cr2"), Some("IMG_1.xmp"));
    let listed = FolderSidecars::new(["IMG_1.mov", "IMG_1.xmp", "IMG_1.mov.xmp"]);
    assert_eq!(listed.sidecar_of("IMG_1.mov"), Some("IMG_1.mov.xmp"));
    assert_ne!(metadata_key(video), metadata_key(r"C:\shots\IMG_1.jpg"));
}

#[test]
fn a_photo_named_after_a_video_does_not_own_the_videos_sidecar() {
    let raw = r"C:\shots\clip.mp4.cr2";
    let jpeg = r"C:\shots\clip.mp4.jpg";
    for photo in [raw, jpeg] {
        let fs = disk(&[CLIP, CLIP_XMP, photo]);
        assert!(carried(&fs, photo).is_empty(), "{photo}");
        // The name is about to be taken: the photo is not there yet.
        assert!(
            !would_own_base(&disk(&[CLIP, CLIP_XMP]), photo, &[]).unwrap(),
            "{photo}"
        );
        assert_eq!(read_photo_sidecar(&fs, photo).unwrap(), None, "{photo}");
        assert_eq!(carried(&fs, CLIP), [CLIP_XMP]);
    }
    assert_eq!(
        sidecar_target(&disk(&[CLIP, raw]), raw).unwrap(),
        Err(TargetRefusal::SidecarOfAnotherImage)
    );
    let listed = FolderSidecars::new(["clip.mp4", "clip.mp4.xmp", "clip.mp4.cr2"]);
    assert_eq!(listed.sidecar_of("clip.mp4.cr2"), None);

    // Without the video the name is the photo's base sidecar, as before.
    let fs = disk(&[CLIP_XMP, raw]);
    assert_eq!(carried(&fs, raw), [CLIP_XMP]);
    assert!(would_own_base(&disk(&[CLIP_XMP]), raw, &[]).unwrap());
}

struct Env {
    disk: Arc<FakeFileSystem>,
    bin: Arc<FakeRecycleBin>,
    journal: Arc<OperationJournal>,
}

impl Env {
    /// A video with its marks, beside a photo of the same base name with its own.
    fn new() -> Self {
        let disk = Arc::new(disk(&[CLIP, CLIP_XMP, PHOTO, PHOTO_XMP]));
        let bin = Arc::new(FakeRecycleBin::new(disk.clone()));
        let fs: Arc<dyn FileSystem> = disk.clone();
        let recycle_bin: Arc<dyn RecycleBin> = bin.clone();
        let journal = Arc::new(OperationJournal::with_options(
            &AppPaths::new(Path::new(r"C:\data"), None, false),
            fs,
            Arc::new(FakeClock::new()),
            OperationJournalOptions {
                recycle_bin: Some(recycle_bin),
                ..OperationJournalOptions::default()
            },
        ));
        Self { disk, bin, journal }
    }

    fn service(&self) -> FileActionService {
        FileActionService::new(
            self.journal.clone(),
            self.disk.clone(),
            Arc::new(FakeClock::new()),
            self.bin.clone(),
        )
        .with_carry_sidecars(Arc::new(|| true))
    }

    fn run(&self, operation: FileOperationType) -> FileActionResult {
        let mut request = FileActionRequest::new(CLIP, operation);
        request.destination = (operation != FileOperationType::Recycle).then(|| "Sorted".to_owned());
        self.service().execute(&request, &CancelToken::none())
    }

    fn undo(&self, result: &FileActionResult) {
        let mut undo = UndoService::new(
            self.journal.clone(),
            self.disk.clone(),
            self.bin.clone(),
            Arc::new(EnglishUndoTexts),
        );
        undo.register(result);
        let undone = undo.undo_last();
        assert!(undone.succeeded, "{:?}", undone.error_message);
    }

    fn assert_exist(&self, paths: &[&str], expected: bool) {
        for path in paths {
            assert_eq!(self.disk.file_exists(Path::new(path)), expected, "{path}");
        }
    }
}

const MOVED: [&str; 2] = [r"C:\shots\Sorted\clip.mp4", r"C:\shots\Sorted\clip.mp4.xmp"];
const PHOTOS_OWN: [&str; 2] = [r"C:\shots\Sorted\clip.jpg", r"C:\shots\Sorted\clip.xmp"];

#[test]
fn a_videos_sidecar_travels_with_a_move_and_its_undo() {
    let env = Env::new();

    let result = env.run(FileOperationType::Move);

    assert!(result.succeeded, "{:?}", result.error);
    env.assert_exist(&MOVED, true);
    env.assert_exist(&[CLIP, CLIP_XMP], false);
    env.assert_exist(&[PHOTO, PHOTO_XMP], true);
    env.assert_exist(&PHOTOS_OWN, false);

    env.undo(&result);

    env.assert_exist(&[CLIP, CLIP_XMP, PHOTO, PHOTO_XMP], true);
    env.assert_exist(&MOVED, false);
}

#[test]
fn a_videos_sidecar_is_copied_with_it() {
    let env = Env::new();

    let result = env.run(FileOperationType::Copy);

    assert!(result.succeeded, "{:?}", result.error);
    env.assert_exist(&MOVED, true);
    env.assert_exist(&[CLIP, CLIP_XMP, PHOTO, PHOTO_XMP], true);
    env.assert_exist(&PHOTOS_OWN, false);
}

#[test]
fn a_videos_sidecar_is_recycled_and_restored_with_it() {
    let env = Env::new();

    let result = env.run(FileOperationType::Recycle);

    assert!(result.succeeded, "{:?}", result.error);
    env.assert_exist(&[CLIP, CLIP_XMP], false);
    env.assert_exist(&[PHOTO, PHOTO_XMP], true);

    env.undo(&result);

    env.assert_exist(&[CLIP, CLIP_XMP, PHOTO, PHOTO_XMP], true);
}

#[test]
fn a_videos_sidecar_takes_its_new_name_and_undo_returns_it() {
    let env = Env::new();
    let renamed = [r"C:\shots\trip.mp4", r"C:\shots\trip.mp4.xmp"];

    let result = env.service().rename(
        &RenameRequest {
            source: CLIP.to_owned(),
            new_file_name: "trip.mp4".to_owned(),
        },
        &CancelToken::none(),
    );

    assert!(result.succeeded, "{:?}", result.error);
    env.assert_exist(&renamed, true);
    env.assert_exist(&[CLIP, CLIP_XMP], false);
    env.assert_exist(&[PHOTO, PHOTO_XMP], true);

    env.undo(&result);

    env.assert_exist(&[CLIP, CLIP_XMP, PHOTO, PHOTO_XMP], true);
    env.assert_exist(&renamed, false);
}

fn listed(catalog: &ReviewCatalog) -> Vec<String> {
    catalog.paths().iter().cloned().collect()
}

#[test]
fn an_undone_video_gets_an_entry_only_in_a_list_that_shows_videos() {
    let mut catalog = ReviewCatalog::new();
    catalog.reset(vec![CatalogEntry::new(PHOTO).unwrap()], RawPairMode::Separate, None);
    let files = [CLIP.to_owned(), CLIP_XMP.to_owned()];

    assert!(!catalog.restore(CLIP, 1));
    assert!(!catalog.restore_members(&files, 1, None, false));
    assert_eq!(listed(&catalog), [PHOTO]);

    catalog.set_videos_listed(true);
    assert!(catalog.restore_members(&files, 1, None, false));
    assert_eq!(listed(&catalog), [PHOTO, CLIP]);
    catalog.remove(CLIP);
    assert!(catalog.restore(CLIP, 0));
    assert_eq!(listed(&catalog), [CLIP, PHOTO]);
}
