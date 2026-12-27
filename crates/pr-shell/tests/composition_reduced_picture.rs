//! Rust-only: reduced pictures with the saved edits, made by the real decoders and the WIC encoder under a `TempRoot`.
#![cfg(windows)]

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource, is_plain_jpeg};
use pr_core::app_paths::AppPaths;
use pr_core::edit::blob_store::{Blob, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{Locals, Point, Removal, RemovalMade};
use pr_core::edit::recipe::{CropRecipe, EditRecipe, RawRecipe};
use pr_core::edit::store::{EditStore, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_shell::composition::reduced_picture::{ReducedPictures, standalone};
use pr_test_support::TempRoot;

/// A 400 x 200 grey JPEG with an EXIF block after its first marker.
fn photo_bytes() -> Vec<u8> {
    let mut pixels = PixelBuffer::allocate(400, 200, PixelLayout::Bgr32).expect("allocate");
    pixels.bytes_mut().expect("bytes").fill(100);
    let mut plain = Vec::new();
    encode_jpeg(&pixels, &mut plain, 90).expect("encode");
    let mut jpeg = plain[..2].to_vec();
    // An empty little-endian TIFF block.
    let exif = b"Exif\0\0II*\0\x08\0\0\0\0\0\0\0\0\0";
    jpeg.extend_from_slice(&[0xFF, 0xE1]);
    jpeg.extend_from_slice(&u16::try_from(exif.len() + 2).expect("short").to_be_bytes());
    jpeg.extend_from_slice(exif);
    jpeg.extend_from_slice(&plain[2..]);
    jpeg
}

struct Scene {
    root: TempRoot,
    paths: AppPaths,
    photo: String,
}

impl Scene {
    fn new() -> Self {
        let root = TempRoot::new("reduced-picture");
        let paths = AppPaths::new(root.path(), None, false);
        let path = root.join("a.jpg");
        std::fs::write(&path, photo_bytes()).expect("write the photo");
        let photo = path.to_string_lossy().into_owned();
        Self { root, paths, photo }
    }

    fn pictures(&self) -> ReducedPictures {
        standalone(
            Arc::new(PhysicalFileSystem),
            &self.paths,
            self.root.path(),
            false,
            false,
        )
        .expect("pictures")
    }

    fn save(&self, recipe: &EditRecipe) {
        let bytes = std::fs::read(&self.photo).expect("read the photo");
        let identity = identify(&mut Cursor::new(bytes)).expect("identity");
        EditStore::new(Arc::new(PhysicalFileSystem), self.paths.edits_file())
            .save(&self.photo, identity.fingerprint, recipe)
            .expect("save");
    }

    fn damage_edits(&self) {
        let file = self.paths.edits_file();
        std::fs::create_dir_all(file.parent().expect("a folder")).expect("folder");
        std::fs::write(file, b"damaged").expect("write");
    }

    fn render(&self, held: Option<EditLook>, side: i32) -> Result<ReducedPicture, ReducedPictureError> {
        self.pictures().render(&self.photo, held, side, &CancelToken::new())
    }
}

fn square() -> EditRecipe {
    EditRecipe {
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            size: 1000,
            ..CropRecipe::default()
        }),
        ..EditRecipe::default()
    }
}

fn sides(picture: &ReducedPicture) -> (i32, i32) {
    (picture.width, picture.height)
}

/// Every file under `folder` with its bytes.
fn files(folder: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder).expect("list") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            let bytes = std::fs::read(&path).expect("read");
            found.push((path, bytes));
        }
    }
    found.sort();
    found
}

#[test]
fn the_picture_fits_the_side_is_not_enlarged_and_has_no_metadata() {
    let scene = Scene::new();
    assert!(!is_plain_jpeg(&photo_bytes()), "the source has EXIF");

    let small = scene.render(None, 100).expect("render");
    assert_eq!(sides(&small), (100, 50));
    assert!(!small.edited);
    assert!(is_plain_jpeg(&small.jpeg));

    assert_eq!(sides(&scene.render(None, 4000).expect("render")), (400, 200));
    // A side below the shortest is taken as that.
    assert_eq!(sides(&scene.render(None, 1).expect("render")), (64, 32));
}

#[test]
fn a_saved_crop_is_applied_and_nothing_in_the_folder_changes() {
    let scene = Scene::new();
    let unedited = files(scene.root.path());
    scene.render(None, 100).expect("render");
    assert_eq!(files(scene.root.path()), unedited);

    scene.save(&square());
    let before = files(scene.root.path());

    let picture = scene.render(None, 100).expect("render");

    assert_eq!(sides(&picture), (100, 100));
    assert!(picture.edited);
    assert_eq!(files(scene.root.path()), before);
}

#[test]
fn a_copy_of_an_edited_photo_is_shown_edited_without_an_entry_of_its_own() {
    let mut scene = Scene::new();
    scene.save(&square());
    let copy = scene.root.join("b.jpg");
    std::fs::copy(&scene.photo, &copy).expect("copy");
    scene.photo = copy.to_string_lossy().into_owned();
    let before = files(scene.root.path());

    let picture = scene.render(None, 100).expect("render");

    assert_eq!(sides(&picture), (100, 100));
    assert_eq!(files(scene.root.path()), before);
}

#[test]
fn a_copy_whose_originals_disagree_is_refused_rather_than_shown_unedited() {
    let mut scene = Scene::new();
    scene.save(&square());
    let original = scene.photo.clone();
    let second = scene.root.join("b.jpg");
    std::fs::copy(&original, &second).expect("copy");
    scene.photo = second.to_string_lossy().into_owned();
    scene.save(&EditRecipe {
        exposure: 100,
        ..EditRecipe::default()
    });
    let third = scene.root.join("c.jpg");
    std::fs::copy(&original, &third).expect("copy");
    scene.photo = third.to_string_lossy().into_owned();

    assert_eq!(scene.render(None, 100), Err(ReducedPictureError::EditUnreadable));
}

#[test]
fn an_edit_saved_after_the_first_picture_is_seen() {
    let scene = Scene::new();
    scene.save(&EditRecipe {
        exposure: 100,
        ..EditRecipe::default()
    });
    let pictures = scene.pictures();
    let render = || pictures.render(&scene.photo, None, 100, &CancelToken::new());
    assert_eq!(sides(&render().expect("render")), (100, 50));

    scene.save(&square());

    assert_eq!(sides(&render().expect("render")), (100, 100));
}

#[test]
fn unreadable_edits_refuse_unless_the_look_is_held() {
    let scene = Scene::new();
    scene.damage_edits();

    assert_eq!(scene.render(None, 100), Err(ReducedPictureError::EditUnreadable));
    assert_eq!(
        sides(&scene.render(Some(EditLook::default()), 100).expect("render")),
        (100, 50)
    );
}

#[test]
fn the_held_look_wins_over_the_saved_one() {
    let scene = Scene::new();
    scene.save(&square());

    let picture = scene.render(Some(EditLook::default()), 100).expect("render");

    assert_eq!(sides(&picture), (100, 50));
    assert!(!picture.edited);
}

#[test]
fn a_removal_without_its_pixels_refuses() {
    let scene = Scene::new();
    let patch = BlobStore::new(Arc::new(PhysicalFileSystem), scene.root.join("blobs"))
        .put(&Blob {
            kind: BlobKind::Patch,
            shape: BlobShape {
                width: 1,
                height: 1,
                source_width: 4,
                source_height: 4,
            },
            pixels: vec![255; 4],
        })
        .expect("key");
    let removal = Removal {
        on: true,
        strokes: Vec::new(),
        patch,
        pixels: None,
        area: (Point { x: 0, y: 0 }, Point { x: 50_000, y: 50_000 }),
        opacity: 100,
        feather: 0,
        raw: RawRecipe::default(),
        made: RemovalMade { of: None, noise: None },
    };
    let held = EditLook {
        locals: Some(Arc::new(Locals {
            removals: vec![Arc::new(removal)],
            ..Locals::default()
        })),
        ..EditLook::default()
    };

    let refused = scene.render(Some(held), 100);

    assert!(
        matches!(refused, Err(ReducedPictureError::EditNotDrawable(_))),
        "{refused:?}"
    );
}

#[test]
fn a_photo_that_is_gone_is_missing_also_when_the_edits_cannot_say() {
    let scene = Scene::new();
    std::fs::remove_file(&scene.photo).expect("remove");
    assert_eq!(scene.render(None, 100), Err(ReducedPictureError::Missing));

    scene.damage_edits();
    assert_eq!(scene.render(None, 100), Err(ReducedPictureError::Missing));
}

#[test]
fn a_cancel_before_the_start_gives_nothing() {
    let scene = Scene::new();
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = scene.pictures().render(&scene.photo, None, 100, &cancel);

    assert_eq!(result, Err(ReducedPictureError::Canceled));
}
