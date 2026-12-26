//! Rust-only: the stored denoised picture (`wic::base_picture`) through WIC and a blob store in a temporary folder.

use std::path::PathBuf;
use std::sync::Arc;

use pr_core::edit::blob_store::{BlobKey, BlobStore, GetError, PutError};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::ai::base_file::{BaseInfo, SourceMark};
use pr_imaging::raw_linear::{HighlightMode, LinearImage};
use pr_platform_win::wic::base_picture::{BaseError, BaseWriter, apply_denoised};
use pr_test_support::TempRoot;

const WIDTH: u32 = 70;
/// More than two bands of the reader.
const HEIGHT: u32 = 150;

struct Rig {
    blobs: BlobStore,
    folder: PathBuf,
    // Removed last.
    _root: TempRoot,
}

fn rig() -> Rig {
    let root = TempRoot::new("base-picture");
    let folder = root.path().to_path_buf();
    Rig {
        blobs: BlobStore::new(Arc::new(PhysicalFileSystem), folder.clone()),
        folder,
        _root: root,
    }
}

/// Samples that differ by channel and by position.
fn samples() -> Vec<u16> {
    (0..WIDTH * HEIGHT * 3).map(|i| (i * 7 % 65_521) as u16).collect()
}

fn black() -> LinearImage {
    LinearImage {
        width: WIDTH as i32,
        height: HEIGHT as i32,
        rgb: vec![0; (WIDTH * HEIGHT * 3) as usize],
        scale: 1.0,
    }
}

impl Rig {
    fn store(&self) -> BlobKey {
        let temp = self.folder.join("picture.tmp");
        let mut writer = BaseWriter::create(temp, WIDTH, HEIGHT).expect("writer");
        // Pieces of 1, 100 and 49 rows.
        let all = samples();
        let row = (WIDTH * 3) as usize;
        for rows in [&all[..row], &all[row..101 * row], &all[101 * row..]] {
            writer.write_rows(rows).expect("rows");
        }
        let info = BaseInfo {
            scale: 1.0,
            highlight: HighlightMode::Clip,
            source: SourceMark::of(&black()),
        };
        writer.finish(&self.blobs, info).expect("stored")
    }

    fn apply(&self, key: BlobKey, image: &mut LinearImage, highlight: HighlightMode) -> Result<(), BaseError> {
        apply_denoised(&self.blobs, key, image, highlight, 100, &CancelToken::new())
    }

    fn files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.folder)
            .expect("folder")
            .map(|entry| entry.expect("entry").path())
            .collect()
    }
}

#[test]
fn every_sample_comes_back_and_only_the_blob_is_left() {
    let rig = rig();
    let key = rig.store();
    assert_eq!(rig.files(), [rig.blobs.path(key)]);
    let mut image = black();
    rig.apply(key, &mut image, HighlightMode::Clip).expect("applied");
    assert_eq!(image.rgb, samples());
}

#[test]
fn strength_0_reads_nothing() {
    let rig = rig();
    let missing = BlobKey::parse(&"0".repeat(64)).expect("key");
    let mut image = black();
    apply_denoised(
        &rig.blobs,
        missing,
        &mut image,
        HighlightMode::Clip,
        0,
        &CancelToken::new(),
    )
    .expect("nothing to do");
    assert_eq!(image, black());
}

#[test]
fn a_cut_file_and_another_decode_change_nothing() {
    let rig = rig();
    let key = rig.store();
    let mut image = black();
    let other = rig.apply(key, &mut image, HighlightMode::Blend);
    assert!(matches!(other, Err(BaseError::BadContent)), "{other:?}");
    image.width -= 1;
    image.rgb.truncate(((WIDTH - 1) * HEIGHT * 3) as usize);
    let smaller = rig.apply(key, &mut image, HighlightMode::Clip);
    assert!(matches!(smaller, Err(BaseError::BadContent)), "{smaller:?}");

    let path = rig.blobs.path(key);
    let bytes = std::fs::read(&path).expect("read");
    std::fs::write(&path, &bytes[..bytes.len() / 2]).expect("cut");
    let mut image = black();
    let cut = rig.apply(key, &mut image, HighlightMode::Clip);
    assert!(matches!(cut, Err(BaseError::Read(GetError::Damaged))), "{cut:?}");
    assert_eq!(image, black());
}

#[test]
fn the_picture_of_another_photo_is_not_mixed_in() {
    let rig = rig();
    let key = rig.store();
    let mut image = black();
    // The same size and camera at the same path, another scene.
    image.rgb.fill(20_000);
    let before = image.clone();
    let other = rig.apply(key, &mut image, HighlightMode::Clip);
    assert!(matches!(other, Err(BaseError::OtherPhoto)), "{other:?}");
    assert_eq!(image, before);
}

#[test]
fn a_size_the_store_cannot_take_is_refused_before_any_file() {
    let rig = rig();
    let refused = BaseWriter::create(rig.folder.join("picture.tmp"), 20_000, 20_000);
    assert!(
        matches!(refused, Err(BaseError::Store(PutError::Invalid))),
        "{refused:?}"
    );
    assert!(rig.files().is_empty());
}

#[test]
fn an_unfinished_picture_leaves_no_file() {
    let rig = rig();
    let temp = rig.folder.join("picture.tmp");
    let mut writer = BaseWriter::create(temp, WIDTH, HEIGHT).expect("writer");
    writer.write_rows(&samples()[..(WIDTH * 3) as usize]).expect("row");
    drop(writer);
    assert!(rig.files().is_empty());
}
