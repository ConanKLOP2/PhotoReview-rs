//! Tests for `pr_core::file_actions::companions` and the companion types of `file_actions::types`.
//! Rust-only feature (`docs/LIGHTROOM-PLAN.md` R3): there is no C# test to port.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use crate::common_file_actions::{Fixture, single};
use pr_core::file_actions::companions::{find_companions, would_own_base};
use pr_core::file_actions::types::{
    Companion, CompanionActionRequest, CompanionKind, FileActionRequest, PhotoCompanions,
};
use pr_core::model::FileOperationType;
use pr_test_support::{FakeFileSystem, FsOp};

fn fs_with(files: &[&str]) -> FakeFileSystem {
    let fs = FakeFileSystem::new();
    fs.add_dir(r"C:\shots");
    for file in files {
        fs.add_file(file, b"x");
    }
    fs
}

fn found(fs: &FakeFileSystem, photo: &str) -> PhotoCompanions {
    find_companions(fs, photo).expect("the folder can be listed")
}

fn paths(companions: &PhotoCompanions) -> Vec<(&str, CompanionKind, bool)> {
    companions
        .companions
        .iter()
        .map(|c| (c.path.as_str(), c.kind, c.shared))
        .collect()
}

#[test]
fn raw_with_xmp_and_acr_carries_both_in_order() {
    let fs = fs_with(&[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.acr", r"C:\shots\IMG_1.xmp"]);
    let result = found(&fs, r"C:\shots\IMG_1.cr2");
    assert_eq!(
        paths(&result),
        [
            (r"C:\shots\IMG_1.xmp", CompanionKind::Xmp, false),
            (r"C:\shots\IMG_1.acr", CompanionKind::Acr, false),
        ]
    );
    assert!(result.unresolved.is_empty());
}

#[test]
fn raw_with_acr_only_carries_the_acr() {
    let fs = fs_with(&[r"C:\shots\IMG_1.nef", r"C:\shots\IMG_1.acr"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.nef")),
        [(r"C:\shots\IMG_1.acr", CompanionKind::Acr, false)]
    );
}

#[test]
fn raw_with_qualified_xmp_carries_it_after_the_base_files() {
    let fs = fs_with(&[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.cr2.xmp", r"C:\shots\IMG_1.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.cr2")),
        [
            (r"C:\shots\IMG_1.xmp", CompanionKind::Xmp, false),
            (r"C:\shots\IMG_1.cr2.xmp", CompanionKind::Xmp, false),
        ]
    );
}

#[test]
fn raw_jpeg_pair_the_raw_owns_the_base_sidecar_and_the_jpeg_carries_none() {
    let fs = fs_with(&[
        r"C:\shots\IMG_1.cr2",
        r"C:\shots\IMG_1.jpg",
        r"C:\shots\IMG_1.xmp",
        r"C:\shots\IMG_1.acr",
    ]);
    assert_eq!(found(&fs, r"C:\shots\IMG_1.cr2").carried().count(), 2);
    let jpeg = found(&fs, r"C:\shots\IMG_1.jpg");
    assert!(
        jpeg.companions.is_empty(),
        "a JPEG moved on its own never carries the RAW's sidecar"
    );
}

#[test]
fn raw_jpeg_pair_a_sidecar_named_after_the_jpeg_stays_with_the_jpeg() {
    let fs = fs_with(&[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.jpg", r"C:\shots\IMG_1.jpg.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.jpg")),
        [(r"C:\shots\IMG_1.jpg.xmp", CompanionKind::Xmp, false)]
    );
    assert!(found(&fs, r"C:\shots\IMG_1.cr2").companions.is_empty());
}

#[test]
fn lone_jpeg_with_a_base_sidecar_carries_it() {
    let fs = fs_with(&[r"C:\shots\IMG_2.jpg", r"C:\shots\IMG_2.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_2.jpg")),
        [(r"C:\shots\IMG_2.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn lone_jpeg_without_sidecar_has_no_companions() {
    let fs = fs_with(&[r"C:\shots\IMG_3.jpg"]);
    let result = found(&fs, r"C:\shots\IMG_3.jpg");
    assert_eq!(
        result,
        PhotoCompanions {
            photo: r"C:\shots\IMG_3.jpg".to_owned(),
            ..PhotoCompanions::default()
        }
    );
}

#[test]
fn two_raws_with_one_base_name_share_the_sidecar_and_carry_nothing() {
    let fs = fs_with(&[r"C:\shots\IMG_4.cr2", r"C:\shots\IMG_4.dng", r"C:\shots\IMG_4.xmp"]);
    for photo in [r"C:\shots\IMG_4.cr2", r"C:\shots\IMG_4.dng"] {
        let result = found(&fs, photo);
        assert_eq!(
            paths(&result),
            [(r"C:\shots\IMG_4.xmp", CompanionKind::Xmp, true)],
            "{photo}"
        );
        assert_eq!(result.carried().count(), 0);
        assert_eq!(result.left_behind().count(), 1);
    }
}

#[test]
fn two_images_without_a_raw_share_the_base_sidecar() {
    let fs = fs_with(&[r"C:\shots\IMG_5.jpg", r"C:\shots\IMG_5.png", r"C:\shots\IMG_5.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_5.jpg")),
        [(r"C:\shots\IMG_5.xmp", CompanionKind::Xmp, true)]
    );
}

#[test]
fn letter_case_is_ignored_when_matching_and_kept_in_the_path() {
    let fs = fs_with(&[r"C:\shots\Img_6.CR2", r"C:\shots\IMG_6.XMP", r"C:\shots\img_6.Acr"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\img_6.cr2")),
        [
            (r"C:\shots\IMG_6.XMP", CompanionKind::Xmp, false),
            (r"C:\shots\img_6.Acr", CompanionKind::Acr, false),
        ]
    );
}

#[test]
fn other_names_and_other_folders_are_not_companions() {
    let fs = fs_with(&[
        r"C:\shots\IMG_7.cr2",
        r"C:\shots\IMG_70.xmp",
        r"C:\shots\IMG_7a.xmp",
        r"C:\shots\IMG_7.xmp.bak",
        r"C:\shots\IMG_7.cr2.acr",
        r"C:\other\IMG_7.xmp",
    ]);
    assert!(found(&fs, r"C:\shots\IMG_7.cr2").companions.is_empty());
}

#[test]
fn names_with_dots_match_on_the_whole_base() {
    let fs = fs_with(&[r"C:\shots\IMG.v2.cr2", r"C:\shots\IMG.v2.xmp", r"C:\shots\IMG.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG.v2.cr2")),
        [(r"C:\shots\IMG.v2.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn the_probe_sees_a_photo_that_is_already_gone() {
    let fs = fs_with(&[r"C:\shots\IMG_8.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_8.cr2")),
        [(r"C:\shots\IMG_8.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn a_sidecar_given_as_the_photo_has_no_companions() {
    let fs = fs_with(&[r"C:\shots\IMG_9.xmp", r"C:\shots\IMG_9.cr2"]);
    assert!(found(&fs, r"C:\shots\IMG_9.xmp").companions.is_empty());
}

#[test]
fn a_jpeg_named_after_a_raw_does_not_carry_the_raws_qualified_sidecar() {
    // IMG_1.cr2.jpg has the base name "IMG_1.cr2": the file IMG_1.cr2.xmp is the sidecar of the RAW IMG_1.cr2.
    let fs = fs_with(&[
        r"C:\shots\IMG_1.cr2",
        r"C:\shots\IMG_1.cr2.xmp",
        r"C:\shots\IMG_1.cr2.jpg",
    ]);
    assert!(found(&fs, r"C:\shots\IMG_1.cr2.jpg").companions.is_empty());
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.cr2")),
        [(r"C:\shots\IMG_1.cr2.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn a_jpeg_named_after_a_missing_raw_owns_the_base_sidecar_and_the_acr() {
    let fs = fs_with(&[
        r"C:\shots\IMG_1.cr2.jpg",
        r"C:\shots\IMG_1.cr2.xmp",
        r"C:\shots\IMG_1.cr2.acr",
    ]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.cr2.jpg")),
        [
            (r"C:\shots\IMG_1.cr2.xmp", CompanionKind::Xmp, false),
            (r"C:\shots\IMG_1.cr2.acr", CompanionKind::Acr, false),
        ]
    );
}

#[test]
fn a_gone_photo_with_another_raw_of_the_same_base_shares_the_sidecar() {
    let fs = fs_with(&[r"C:\shots\IMG_4.dng", r"C:\shots\IMG_4.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_4.cr2")),
        [(r"C:\shots\IMG_4.xmp", CompanionKind::Xmp, true)]
    );
}

#[test]
fn a_gone_image_with_another_image_of_the_same_base_shares_the_sidecar() {
    let fs = fs_with(&[r"C:\shots\IMG_4b.png", r"C:\shots\IMG_4b.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_4b.jpg")),
        [(r"C:\shots\IMG_4b.xmp", CompanionKind::Xmp, true)]
    );
}

#[test]
fn a_file_with_a_longer_name_is_not_another_owner_of_the_base_sidecar() {
    // IMG_7.copy.jpg and IMG_7.v2.dng only start with the base name; they do not share IMG_7.xmp.
    let fs = fs_with(&[r"C:\shots\IMG_7.jpg", r"C:\shots\IMG_7.xmp", r"C:\shots\IMG_7.copy.jpg"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_7.jpg")),
        [(r"C:\shots\IMG_7.xmp", CompanionKind::Xmp, false)]
    );
    let raw = fs_with(&[r"C:\shots\IMG_7.cr2", r"C:\shots\IMG_7.xmp", r"C:\shots\IMG_7.v2.dng"]);
    assert_eq!(
        paths(&found(&raw, r"C:\shots\IMG_7.cr2")),
        [(r"C:\shots\IMG_7.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn a_file_that_is_not_an_image_does_not_share_the_base_sidecar() {
    let fs = fs_with(&[
        r"C:\shots\IMG_8.jpg",
        r"C:\shots\IMG_8.xmp",
        r"C:\shots\IMG_8.txt",
        r"C:\shots\IMG_8.mov",
    ]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_8.jpg")),
        [(r"C:\shots\IMG_8.xmp", CompanionKind::Xmp, false)]
    );
}

#[test]
fn a_path_whose_name_is_only_an_extension_is_an_error() {
    let fs = fs_with(&[]);
    let error = find_companions(&fs, r"C:\shots\.cr2").expect_err("no base name");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn a_listed_base_that_cannot_be_inspected_still_counts_as_existing() {
    // `PhysicalFileSystem` answers "not there" for a stat it cannot do; the listing must decide, or the JPEG would take the
    // RAW's sidecar.
    let fs = fs_with(&[
        r"C:\shots\IMG_1.cr2",
        r"C:\shots\IMG_1.cr2.xmp",
        r"C:\shots\IMG_1.cr2.jpg",
    ]);
    fs.fail(FsOp::Stat, r"C:\shots\IMG_1.cr2", io::ErrorKind::PermissionDenied);
    assert!(found(&fs, r"C:\shots\IMG_1.cr2.jpg").companions.is_empty());
}

#[test]
fn a_photo_whose_base_cannot_be_an_image_name_never_stats_it() {
    // "IMG_1" has no image extension, so nothing is looked up and a failing stat of that name changes nothing.
    let fs = fs_with(&[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.xmp"]);
    fs.fail(FsOp::Stat, r"C:\shots\IMG_1", io::ErrorKind::PermissionDenied);
    assert_eq!(found(&fs, r"C:\shots\IMG_1.cr2").carried().count(), 1);
}

#[test]
fn a_missing_folder_is_an_error() {
    let fs = FakeFileSystem::new();
    let error = find_companions(&fs, r"C:\nowhere\IMG_1.cr2").expect_err("no such folder");
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
}

#[test]
fn a_path_without_a_folder_is_an_error() {
    let fs = fs_with(&[]);
    let error = find_companions(&fs, "IMG_1.cr2").expect_err("no folder");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn request_lists_only_the_companions_that_travel() {
    let lookup = PhotoCompanions {
        photo: r"C:\shots\a.cr2".to_owned(),
        companions: vec![
            Companion {
                path: r"C:\shots\a.xmp".to_owned(),
                kind: CompanionKind::Xmp,
                shared: true,
            },
            Companion {
                path: r"C:\shots\a.cr2.xmp".to_owned(),
                kind: CompanionKind::Xmp,
                shared: false,
            },
        ],
        unresolved: Vec::new(),
    };
    let request = CompanionActionRequest::new(
        FileActionRequest::new(r"C:\shots\a.cr2", FileOperationType::Move),
        lookup,
    );
    assert_eq!(request.carried_paths(), [r"C:\shots\a.cr2.xmp"]);
    assert_eq!(request.companions.left_behind().count(), 1);
}

/// RAW formats the app does not open. Lightroom still writes `<base>.xmp` for them.
const UNOPENABLE_RAW: [&str; 27] = [
    "3fr", "ari", "arq", "bay", "cap", "crw", "cs1", "dcr", "dcs", "drf", "erf", "fff", "gpr", "iiq", "k25", "kdc",
    "mdc", "mef", "mos", "mrw", "nrw", "ori", "pef", "ptx", "raw", "rwl", "rwz",
];

#[test]
fn a_raw_the_app_cannot_open_owns_the_base_sidecar_which_stays_and_is_reported() {
    let others = ["sr2", "srf", "srw", "x3f", "pxn", "PEF"];
    for extension in UNOPENABLE_RAW.iter().chain(&others) {
        let raw = format!(r"C:\shots\IMG_1.{extension}");
        let fs = fs_with(&[
            &raw,
            r"C:\shots\IMG_1.jpg",
            r"C:\shots\IMG_1.xmp",
            r"C:\shots\IMG_1.acr",
            r"C:\shots\IMG_1.jpg.xmp",
        ]);
        let result = found(&fs, r"C:\shots\IMG_1.jpg");
        assert_eq!(
            paths(&result),
            [
                (r"C:\shots\IMG_1.xmp", CompanionKind::Xmp, true),
                (r"C:\shots\IMG_1.acr", CompanionKind::Acr, true),
                (r"C:\shots\IMG_1.jpg.xmp", CompanionKind::Xmp, false),
            ],
            "{extension}"
        );
    }
}

#[test]
fn a_raw_the_app_cannot_open_shares_the_sidecar_of_an_openable_raw() {
    let fs = fs_with(&[r"C:\shots\IMG_1.cr2", r"C:\shots\IMG_1.pef", r"C:\shots\IMG_1.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\IMG_1.cr2")),
        [(r"C:\shots\IMG_1.xmp", CompanionKind::Xmp, true)]
    );
}

// Olympus high-res shot: `P1.ORI` is the source frame the camera keeps beside `P1.ORF`.
#[test]
fn an_ori_beside_its_orf_does_not_share_the_sidecar() {
    let fs = fs_with(&[
        r"C:\shots\P1.ORF",
        r"C:\shots\P1.ORI",
        r"C:\shots\P1.jpg",
        r"C:\shots\P1.xmp",
    ]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\P1.ORF")),
        [(r"C:\shots\P1.xmp", CompanionKind::Xmp, false)]
    );
    assert!(found(&fs, r"C:\shots\P1.jpg").companions.is_empty());
    assert!(found(&fs, r"C:\shots\P1.ORI").companions.is_empty(), "it is the ORF's");
}

#[test]
fn an_ori_stays_an_owner_beside_any_other_raw() {
    let fs = fs_with(&[r"C:\shots\P1.cr2", r"C:\shots\P1.ori", r"C:\shots\P1.xmp"]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\P1.cr2")),
        [(r"C:\shots\P1.xmp", CompanionKind::Xmp, true)]
    );
    // A third RAW still shares the sidecar with the ORF.
    let fs = fs_with(&[
        r"C:\shots\P1.orf",
        r"C:\shots\P1.ori",
        r"C:\shots\P1.cr2",
        r"C:\shots\P1.xmp",
    ]);
    assert_eq!(
        paths(&found(&fs, r"C:\shots\P1.orf")),
        [(r"C:\shots\P1.xmp", CompanionKind::Xmp, true)]
    );
}

#[test]
fn an_ori_does_not_hold_the_base_name_back_from_its_orf() {
    let fs = fs_with(&[r"C:\shots\P2.ORI"]);
    let leaving = [r"C:\shots\P1.ORF".to_owned()];
    let own = |photo| would_own_base(&fs, photo, &leaving).expect("the folder can be listed");
    assert!(own(r"C:\shots\P2.ORF"));
    assert!(!own(r"C:\shots\P2.cr2"));
    assert!(!own(r"C:\shots\P2.jpg"));
}

#[test]
fn a_jpeg_beside_an_openable_raw_reports_nothing_even_with_another_raw_there() {
    // The openable RAW is on screen and speaks for the sidecar.
    let fs = fs_with(&[
        r"C:\shots\IMG_1.cr2",
        r"C:\shots\IMG_1.pef",
        r"C:\shots\IMG_1.jpg",
        r"C:\shots\IMG_1.xmp",
    ]);
    assert!(found(&fs, r"C:\shots\IMG_1.jpg").companions.is_empty());
}

#[test]
fn the_qualified_sidecar_of_an_unopenable_raw_is_not_the_base_sidecar_of_its_namesake() {
    let fs = fs_with(&[
        r"C:\shots\IMG_1.pef",
        r"C:\shots\IMG_1.pef.xmp",
        r"C:\shots\IMG_1.pef.jpg",
    ]);
    assert!(found(&fs, r"C:\shots\IMG_1.pef.jpg").companions.is_empty());
}

#[test]
fn a_carried_move_or_copy_lists_the_source_and_the_destination_once_each() {
    for operation in [FileOperationType::Move, FileOperationType::Copy] {
        let mut fx = Fixture::new();
        fx.service = fx.service.with_carry_sidecars(Arc::new(|| true));
        fx.add_file(r"C:\photos\IMG_0001.JPG", 40);
        fx.add_file(r"C:\photos\IMG_0001.xmp", 5);
        let listed = Arc::new(Mutex::new(Vec::<PathBuf>::new()));
        let seen = Arc::clone(&listed);
        fx.hooks
            .set_enumerate_files_hook(Some(Arc::new(move |directory: &Path| {
                if directory.starts_with(r"C:\photos") {
                    seen.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(directory.to_path_buf());
                }
                None
            })));

        let result = fx.run(&single(r"C:\photos\IMG_0001.JPG", operation, Some("sel")));

        assert!(result.succeeded, "{operation:?}: {:?}", result.error);
        assert_eq!(
            *listed.lock().unwrap_or_else(PoisonError::into_inner),
            [PathBuf::from(r"C:\photos"), PathBuf::from(r"C:\photos\sel")],
            "{operation:?}"
        );
    }
}
