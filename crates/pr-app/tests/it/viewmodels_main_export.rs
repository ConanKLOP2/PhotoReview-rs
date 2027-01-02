//! The JPEG export of `MainViewModel` (`docs/LIGHTROOM-PLAN.md`, E6) over files under a `TempRoot`, with a fake
//! exporter and a fake edit source. Rust-only, no C# counterpart. A held `PhotoReviewRs.Export` job is an export still
//! running.

use crate::support;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::develop::{
    EditAnswer, EditHandle, EditLook, EditSource, StoreEditSource, render_platform_image,
};
use pr_app::coordinators::export::{
    EXPORT_SETTINGS_THREAD, EXPORT_THREAD, ExportEdit, ExportFailure, ExportNote, ExportOptions, ExportRequest,
    ExportStage, Exported, JpegExporter, Upscale, UpscaleFailure, fit_longest_side,
};
use pr_app::localization::export_texts;
use pr_app::localization::feature_texts::{self, ExportText, FeatureText};
use pr_app::menus::export::ExportMenuAction;
use pr_core::abstractions::UiAction;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::MERGED_FOLDER;
use pr_core::edit::export_settings::{ExportChanges, ExportStore, Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::model::RawPairMode;
use pr_core::sync::CancelToken;
use pr_imaging::develop::{CropRecipe, ToneRecipe};
use pr_test_support::TempRoot;
use support::main_env::{EnvOptions, MainEnv};
use support::preview_fakes::lock;

struct Exporter {
    requests: Mutex<Vec<ExportRequest>>,
    /// `None`: a finished 6000 x 4000 file named after the source.
    failure: Mutex<Option<ExportFailure>>,
    panics: AtomicBool,
}

impl Exporter {
    fn requests(&self) -> Vec<ExportRequest> {
        lock(&self.requests).clone()
    }
}

impl JpegExporter for Exporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        stage(ExportStage::Processing);
        assert!(!self.panics.load(Ordering::SeqCst), "scripted panic");
        match lock(&self.failure).clone() {
            Some(failure) => Err(failure),
            None => Ok(Exported {
                path: {
                    let mut path =
                        PathBuf::from("Export").join(Path::new(&request.source).file_name().unwrap_or_default());
                    if request.options.format == ExportFormat::Dng {
                        path.set_extension("dng");
                    }
                    path
                },
                width: 6000,
                height: 4000,
                bytes: 12,
                preview_only: request.source.ends_with("raw.jpg"),
                levels16: request
                    .options
                    .format
                    .sixteen()
                    .then_some(request.source.ends_with("raw.jpg")),
                notes: match request.options.format {
                    ExportFormat::Dng => vec![ExportNote::Tone, ExportNote::Crop],
                    ExportFormat::JpegHdr => vec![ExportNote::NoHighlights],
                    _ => Vec::new(),
                },
            }),
        }
    }
}

struct Edits(EditAnswer);

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        self.0.clone()
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Err("not used".to_owned())
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// The book read at folder load says `cached`; edit mode reads `fresh`.
struct Stale {
    cached: EditAnswer,
    fresh: EditRecipe,
}

impl EditSource for Stale {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        self.cached.clone()
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.fresh.clone(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

/// Edit mode opened on the first photo and its recipe read.
fn reading(cached: EditAnswer, fresh: EditRecipe) -> Rig {
    let mut rig = Rig::with_source(Some(Arc::new(Stale { cached, fresh })));
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
    assert!(rig.env.vm.edit_recipe().is_some());
    rig
}

struct Rig {
    env: MainEnv,
    exporter: Arc<Exporter>,
}

impl Rig {
    /// A folder of two photos, opened, with a fake exporter.
    fn new() -> Self {
        Self::with_source(None)
    }

    /// `edits` is connected before the folder opens, like in the app.
    fn with_source(edits: Option<Arc<dyn EditSource>>) -> Self {
        let mut env = MainEnv::new();
        if let Some(edits) = edits {
            env.vm.set_develop(edits, Arc::new(render_platform_image));
        }
        let exporter = Arc::new(Exporter {
            requests: Mutex::new(Vec::new()),
            failure: Mutex::new(None),
            panics: AtomicBool::new(false),
        });
        env.vm.set_exporter(exporter.clone());
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
        env.open(&folder);
        Self { env, exporter }
    }

    fn with_edit(answer: EditAnswer) -> Self {
        let mut rig = Self::new();
        rig.env
            .vm
            .set_develop(Arc::new(Edits(answer)), Arc::new(render_platform_image));
        rig
    }

    fn hold(&mut self) {
        self.env
            .settle_holding("the export to stay queued", &[EXPORT_THREAD], |_| false);
    }

    fn jobs(&self) -> usize {
        self.env.runner.count_of(EXPORT_THREAD)
    }
}

fn sentence(text: ExportText<'_>) -> String {
    feature_texts::english(FeatureText::Export(text))
}

fn failed(file: &str, reason: FeatureText<'_>) -> String {
    let reason = feature_texts::english(reason);
    sentence(ExportText::Failed { file, reason: &reason })
}

fn waiter() -> (Arc<AtomicBool>, UiAction) {
    let ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&ran);
    (ran, Box::new(move || flag.store(true, Ordering::SeqCst)))
}

#[test]
fn export_without_saved_edit_sends_a_neutral_edit_and_default_options() {
    let mut rig = Rig::new();

    rig.env.vm.export_current();
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(MainEnv::leaf(&requests[0].source), "1.jpg");
    assert_eq!(requests[0].edit, ExportEdit::default());
    assert_eq!(requests[0].options, ExportOptions::default());
}

#[test]
fn export_of_a_capture_pair_takes_the_member_on_screen() {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_support_enabled = true;
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
        }),
        ..EnvOptions::default()
    });
    let exporter = Arc::new(Exporter {
        requests: Mutex::new(Vec::new()),
        failure: Mutex::new(None),
        panics: AtomicBool::new(false),
    });
    env.vm.set_exporter(exporter.clone());
    let (folder, _) = env.images("album", &["1.jpg", "1.cr3"]);
    env.open(&folder);
    env.vm.toggle_capture_group_member();
    env.settle();

    env.vm.export_current();
    env.settle();

    let requests = exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(MainEnv::leaf(&requests[0].source), "1.cr3");
}

#[test]
fn export_uses_the_saved_tone_and_crop_of_the_current_photo() {
    let look = EditLook {
        tone: ToneRecipe {
            exposure: 50,
            ..ToneRecipe::default()
        },
        crop: Some(CropRecipe {
            size: 500,
            ..CropRecipe::default()
        }),
        ..EditLook::default()
    };
    let mut rig = Rig::with_edit(EditAnswer::Edit(look.clone()));

    rig.env.vm.export_current();
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].edit, look);
}

#[test]
fn export_takes_the_recipe_edit_mode_read_although_the_cached_book_is_older() {
    let fresh = EditRecipe {
        exposure: 100,
        ..EditRecipe::default()
    };
    let mut rig = reading(EditAnswer::Unchanged, fresh.clone());

    rig.env.vm.export_current();
    rig.env.settle();
    rig.env.vm.toggle_edit_mode();
    rig.env.settle();
    rig.env.vm.export_current();
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 2);
    for request in requests {
        assert_eq!(request.edit, EditLook::of(&fresh));
    }
}

#[test]
fn export_is_unedited_when_edit_mode_read_that_the_edit_was_removed() {
    let cached = EditLook {
        tone: ToneRecipe {
            exposure: 50,
            ..ToneRecipe::default()
        },
        ..EditLook::default()
    };
    let mut rig = reading(EditAnswer::Edit(cached), EditRecipe::default());

    rig.env.vm.export_current();
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].edit, ExportEdit::default());
}

#[test]
fn export_with_an_unreadable_edit_fails_and_never_calls_the_exporter() {
    let mut rig = Rig::with_edit(EditAnswer::Unreadable);

    rig.env.vm.export_current();
    rig.env.settle();

    assert!(rig.exporter.requests().is_empty());
    assert_eq!(
        rig.env.vm.status_text(),
        failed("1.jpg", FeatureText::Export(ExportText::EditUnreadable))
    );
}

#[test]
fn export_over_a_damaged_or_newer_edits_file_is_refused_and_names_the_file() {
    for content in [&b"damaged"[..], br#"{"version": 2, "edits": []}"#] {
        let root = TempRoot::new("export-refused");
        let edits = root.join("edits.json");
        std::fs::write(&edits, content).expect("write");
        let source = StoreEditSource::new(Arc::new(PhysicalFileSystem), edits.clone(), Box::new(|_: &str| None));
        let mut rig = Rig::with_source(Some(Arc::new(source)));

        rig.env.vm.export_current();
        rig.env.settle();

        assert!(rig.exporter.requests().is_empty());
        let expected = failed("1.jpg", FeatureText::Export(ExportText::EditUnreadable));
        assert!(expected.contains("edits.json"), "{expected}");
        assert_eq!(rig.env.vm.status_text(), expected);
        assert_eq!(std::fs::read(&edits).expect("read"), content);
    }
}

#[test]
fn export_without_exporter_or_without_photo_does_nothing() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &["1.jpg"]);
    env.open(&folder);
    assert!(env.vm.export_menu_state().is_none());
    env.vm.export_current();
    assert!(!env.vm.is_exporting());

    let mut empty = MainEnv::new();
    empty.vm.set_exporter(Arc::new(Exporter {
        requests: Mutex::new(Vec::new()),
        failure: Mutex::new(None),
        panics: AtomicBool::new(false),
    }));
    assert!(empty.vm.export_menu_state().is_none());
    empty.vm.export_current();
    assert!(!empty.vm.is_exporting());
    assert_eq!(empty.runner.count_of(EXPORT_THREAD), 0);
}

#[test]
fn second_export_while_one_runs_is_refused() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();

    rig.env.vm.export_current();

    assert_eq!(rig.jobs(), 1);
    assert_eq!(rig.env.vm.status_text(), sentence(ExportText::Busy));
    rig.env.settle();
    assert_eq!(rig.exporter.requests().len(), 1);
}

#[test]
fn cancel_export_cancels_once_and_reports_cancelled() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();

    assert!(rig.env.vm.cancel_export());
    assert!(!rig.env.vm.cancel_export(), "already cancelled");
    assert!(rig.env.vm.is_exporting(), "only the worker ends an export");
    assert!(!rig.env.vm.is_idle());
    rig.env.settle();

    assert!(!rig.env.vm.is_exporting());
    assert!(rig.exporter.requests().is_empty());
    assert_eq!(rig.env.vm.status_text(), sentence(ExportText::Canceled));
}

#[test]
fn successful_export_status_names_the_file_and_the_pixel_size() {
    let mut rig = Rig::new();

    rig.env.vm.export_current();
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.starts_with("Exported 1.jpg (6000 × 4000, "), "{status}");
    assert!(!rig.env.vm.is_exporting());
}

#[test]
fn a_16_bit_export_says_whether_the_file_holds_16_bits() {
    // The fake exporter reports 16-bit samples for `raw.jpg` only.
    for (file, format, note) in [
        ("raw.jpg", ExportFormat::Tiff16, Some("Saved in 16 bit.")),
        ("1.jpg", ExportFormat::Png16, Some("Saved with 8-bit levels.")),
        ("1.jpg", ExportFormat::Tiff8, None),
    ] {
        let mut env = MainEnv::new();
        env.vm.set_exporter(Arc::new(Exporter {
            requests: Mutex::new(Vec::new()),
            failure: Mutex::new(None),
            panics: AtomicBool::new(false),
        }));
        let (folder, _) = env.images("album", &[file]);
        env.open(&folder);
        env.vm.apply_export_action(ExportMenuAction::Format(format));

        env.vm.export_current();
        env.settle();

        let status = env.vm.status_text();
        match note {
            Some(note) => assert!(status.ends_with(note), "{status}"),
            None => assert!(!status.contains("Saved"), "{status}"),
        }
    }
}

#[test]
fn a_dng_export_says_what_the_file_is() {
    let mut rig = Rig::new();
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::Format(ExportFormat::Dng));

    rig.env.vm.export_current();
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.starts_with("Exported 1.dng ("), "{status}");
    let said = export_texts::dng_done("en", &[ExportNote::Tone, ExportNote::Crop]);
    assert!(status.ends_with(&said), "{status}");
}

#[test]
fn an_hdr_jpeg_without_highlights_says_it_is_a_normal_jpeg() {
    let mut rig = Rig::new();
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::Format(ExportFormat::JpegHdr));

    rig.env.vm.export_current();
    rig.env.settle();

    let status = rig.env.vm.status_text();
    assert!(status.starts_with("Exported 1.jpg ("), "{status}");
    assert!(status.ends_with(&export_texts::no_highlights("en")), "{status}");
    assert!(!status.contains("DNG"), "{status}");
}

#[test]
fn a_dng_of_a_photo_that_is_not_a_raw_says_why() {
    let mut rig = Rig::new();
    *lock(&rig.exporter.failure) = Some(ExportFailure::NeedsRaw);

    rig.env.vm.export_current();
    rig.env.settle();

    let reason = export_texts::needs_raw("en");
    assert_eq!(
        rig.env.vm.status_text(),
        sentence(ExportText::Failed {
            file: "1.jpg",
            reason: &reason,
        })
    );
}

#[test]
fn the_dng_texts_are_in_both_languages_and_name_every_part_left_out() {
    let all = [
        ExportNote::Tone,
        ExportNote::Colour,
        ExportNote::Detail,
        ExportNote::Masks,
        ExportNote::Spots,
        ExportNote::Removal,
        ExportNote::Geometry,
        ExportNote::Lens,
        ExportNote::Vignette,
        ExportNote::Grain,
        ExportNote::Crop,
        ExportNote::Size,
        ExportNote::Watermark,
    ];
    assert_eq!(
        export_texts::dng_done("en", &[ExportNote::Tone, ExportNote::Crop]),
        "A linear DNG, not a copy of the original RAW mosaic. Not in the DNG: tone, crop."
    );
    assert_eq!(
        export_texts::dng_done("vi", &[ExportNote::Colour]),
        "DNG tuyến tính, không phải bản sao dữ liệu mosaic của RAW gốc. DNG không chứa: màu."
    );
    for note in all {
        for language in ["en", "vi"] {
            assert_ne!(
                export_texts::dng_done(language, &[note]),
                export_texts::dng_done(language, &[])
            );
        }
    }
    assert_ne!(export_texts::needs_raw("en"), export_texts::needs_raw("vi"));
}

#[test]
fn a_preview_only_export_says_so_in_the_status() {
    // The fake exporter reports `raw.jpg` as preview only.
    for (file, preview_only) in [("raw.jpg", true), ("1.jpg", false)] {
        let mut env = MainEnv::new();
        env.vm.set_exporter(Arc::new(Exporter {
            requests: Mutex::new(Vec::new()),
            failure: Mutex::new(None),
            panics: AtomicBool::new(false),
        }));
        let (folder, _) = env.images("album", &[file]);
        env.open(&folder);

        env.vm.export_current();
        env.settle();

        let status = env.vm.status_text();
        assert_eq!(status.contains("embedded preview"), preview_only, "{status}");
    }
}

#[test]
fn each_failure_shows_a_failure_status() {
    let cases = [
        (ExportFailure::PhotoMissing, FeatureText::PhotoMissing),
        (ExportFailure::ReducedOnly, FeatureText::Export(ExportText::ReducedOnly)),
        (ExportFailure::NoFreeName, FeatureText::Export(ExportText::NoFreeName)),
        (
            ExportFailure::Write("disk full".to_owned()),
            FeatureText::Export(ExportText::WriteFailed { detail: "disk full" }),
        ),
    ];
    for (failure, reason) in cases {
        let mut rig = Rig::new();
        *lock(&rig.exporter.failure) = Some(failure.clone());

        rig.env.vm.export_current();
        rig.env.settle();

        assert_eq!(rig.env.vm.status_text(), failed("1.jpg", reason), "{failure:?}");
        assert!(rig.env.vm.status_needs_attention(), "{failure:?}");
    }
}

#[test]
fn a_watermark_that_cannot_be_drawn_is_named_in_both_languages() {
    let mut rig = Rig::new();
    *lock(&rig.exporter.failure) = Some(ExportFailure::Watermark("no picture".to_owned()));

    rig.env.vm.export_current();
    rig.env.settle();

    let reason = export_texts::watermark_failed("en", "no picture");
    assert_eq!(reason, "The watermark could not be drawn: no picture");
    assert_eq!(export_texts::watermark_failed("vi", "x"), "Không vẽ được watermark: x");
    let line = sentence(ExportText::Failed {
        file: "1.jpg",
        reason: &reason,
    });
    assert_eq!(rig.env.vm.status_text(), line);
    assert!(rig.env.vm.status_needs_attention());
}

#[test]
fn a_panicking_exporter_releases_the_running_export() {
    let mut rig = Rig::new();
    rig.exporter.panics.store(true, Ordering::SeqCst);

    rig.env.vm.export_current();
    rig.env.settle();

    assert!(!rig.env.vm.is_exporting());
    assert!(rig.env.vm.status_needs_attention());
}

#[test]
fn navigating_during_an_export_keeps_the_progress_status() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();

    rig.env.vm.next();
    rig.hold();

    assert_eq!(
        rig.env.vm.status_text(),
        sentence(ExportText::Reading { file: "1.jpg" })
    );
}

#[test]
fn close_is_deferred_cancels_the_export_and_the_waiter_runs_only_after_done() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();
    let (ran, close) = waiter();

    assert!(rig.env.vm.defer_close_for_file_action());
    rig.env.vm.show_close_deferred_status();
    assert_eq!(rig.env.vm.status_text(), sentence(ExportText::Closing));
    assert!(!rig.env.vm.when_file_action_idle(close));
    rig.hold();
    assert!(!ran.load(Ordering::SeqCst));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    assert!(rig.exporter.requests().is_empty(), "the close cancelled it");
    assert!(!rig.env.vm.defer_close_for_file_action());
}

#[test]
fn close_session_cancels_the_export() {
    let mut rig = Rig::new();
    rig.env.vm.export_current();

    rig.env.vm.close_session();

    assert!(!rig.env.vm.cancel_export(), "already cancelled");
    rig.env.settle();
    assert!(rig.exporter.requests().is_empty());
}

#[test]
fn close_is_not_deferred_when_no_export_runs() {
    let rig = Rig::new();

    assert!(!rig.env.vm.defer_close_for_file_action());
}

#[test]
fn chosen_quality_and_longest_side_reach_the_next_request() {
    let mut rig = Rig::new();
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::Format(ExportFormat::Tiff16));
    rig.env.vm.apply_export_action(ExportMenuAction::Quality(75));
    rig.env
        .vm
        .apply_export_action(ExportMenuAction::LongestSide(Some(2048)));
    rig.env.vm.apply_export_action(ExportMenuAction::Quality(1));
    rig.env.vm.apply_export_action(ExportMenuAction::LongestSide(Some(7)));

    rig.env.vm.apply_export_action(ExportMenuAction::Run);
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].options,
        ExportOptions {
            format: ExportFormat::Tiff16,
            quality: 75,
            longest_side: Some(2048),
            watermark: None,
            upscale: None,
            target: Default::default(),
            sharpening: Default::default(),
            keywords_rating: false,
            keep_location: false,
        }
    );
}

#[test]
fn opening_a_folder_does_not_load_its_export_folder() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
    let export = Path::new(&folder).join("Export");
    std::fs::create_dir_all(&export).expect("create the Export folder");
    std::fs::write(export.join("3.jpg"), [0xFF, 0xD8, 0xFF, 0xD9]).expect("write the export");

    env.open(&folder);

    assert_eq!(env.vm.catalog().count(), 2);
}

#[test]
fn a_merged_folder_is_left_out_of_its_parent_and_opens_as_a_folder_itself() {
    let mut env = MainEnv::new();
    let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
    let merged = Path::new(&folder).join(MERGED_FOLDER);
    std::fs::create_dir_all(&merged).expect("create the Merged folder");
    std::fs::write(merged.join("1-blend.jpg"), [0xFF, 0xD8, 0xFF, 0xD9]).expect("write the merged picture");

    env.open(&folder);
    assert_eq!(env.vm.catalog().count(), 2);

    env.open(merged.to_str().expect("a Unicode temp path"));
    assert_eq!(env.vm.catalog().count(), 1);
}

#[test]
fn fit_longest_side_never_enlarges_keeps_the_ratio_and_stays_at_least_one_pixel() {
    assert_eq!(fit_longest_side(6000, 4000, None), None);
    assert_eq!(fit_longest_side(6000, 4000, Some(6000)), None);
    assert_eq!(fit_longest_side(800, 600, Some(2048)), None);
    assert_eq!(fit_longest_side(6000, 4000, Some(1600)), Some((1600, 1067)));
    assert_eq!(fit_longest_side(4000, 6000, Some(1600)), Some((1067, 1600)));
    assert_eq!(fit_longest_side(10_000, 1, Some(100)), Some((100, 1)));
    assert_eq!(fit_longest_side(i32::MAX, i32::MAX, Some(4096)), Some((4096, 4096)));
    assert_eq!(fit_longest_side(0, 5000, Some(100)), None);
}

// ---- export.json ----

fn settings_file(env: &MainEnv) -> PathBuf {
    env.paths.export_file()
}

fn store_at(file: &Path) -> Arc<ExportStore> {
    Arc::new(ExportStore::new(Arc::new(PhysicalFileSystem), file.to_path_buf()))
}

fn stored_tiff(file: &Path) {
    let changes = ExportChanges {
        format: Some(ExportFormat::Tiff16),
        ..ExportChanges::default()
    };
    store_at(file).remember(changes).expect("seed export.json");
}

impl Rig {
    /// As [`Rig::new`] with `export.json` of the environment connected before the folder opens; `seed` fills it first.
    fn with_settings(seed: impl FnOnce(&Path)) -> Self {
        let mut env = MainEnv::new();
        let file = settings_file(&env);
        seed(&file);
        env.vm.set_export_store(store_at(&file));
        let exporter = Arc::new(Exporter {
            requests: Mutex::new(Vec::new()),
            failure: Mutex::new(None),
            panics: AtomicBool::new(false),
        });
        env.vm.set_exporter(exporter.clone());
        let (folder, _) = env.images("album", &["1.jpg", "2.jpg"]);
        env.vm
            .open_folder(&folder, None)
            .unwrap_or_else(|error| panic!("open {folder}: {error}"));
        Self { env, exporter }
    }

    /// The first photo on screen, the read of `export.json` still queued.
    fn hold_settings(&mut self) {
        self.env
            .settle_holding("the settings to stay unread", &[EXPORT_SETTINGS_THREAD], |_| false);
        assert_eq!(self.env.runner.count_of(EXPORT_SETTINGS_THREAD), 1);
    }

    fn options(&self) -> ExportOptions {
        self.env.vm.export_menu_state().expect("an export menu").options
    }

    fn choose(&mut self, action: ExportMenuAction) {
        self.env.vm.apply_export_action(action);
    }
}

#[test]
fn a_choice_survives_a_new_view_model() {
    let mut rig = Rig::with_settings(|_| {});
    rig.env.settle();
    assert!(!settings_file(&rig.env).exists(), "a read makes no file");

    rig.choose(ExportMenuAction::Quality(75));
    rig.choose(ExportMenuAction::LongestSide(Some(2048)));
    rig.env.settle();

    let file = settings_file(&rig.env);
    let mut next = MainEnv::new();
    next.vm.set_export_store(store_at(&file));
    next.vm.set_exporter(rig.exporter.clone());
    let (folder, _) = next.images("album", &["1.jpg"]);
    next.open(&folder);
    let options = next.vm.export_menu_state().expect("menu").options;
    assert_eq!((options.quality, options.longest_side), (75, Some(2048)));
}

#[test]
fn a_quality_chosen_before_the_read_keeps_the_stored_format() {
    let mut rig = Rig::with_settings(stored_tiff);
    rig.hold_settings();

    rig.choose(ExportMenuAction::Quality(75));
    rig.env.settle();

    let expected = ExportOptions {
        format: ExportFormat::Tiff16,
        quality: 75,
        longest_side: None,
        watermark: None,
        upscale: None,
        target: Default::default(),
        sharpening: Default::default(),
        keywords_rating: false,
        keep_location: false,
    };
    assert_eq!(rig.options(), expected);
    let file = settings_file(&rig.env);
    assert_eq!(store_at(&file).load().expect("load").last, expected);
}

#[test]
fn an_export_before_the_read_uses_the_stored_options() {
    let mut rig = Rig::with_settings(stored_tiff);
    rig.hold_settings();

    rig.env.vm.export_current();
    rig.env
        .settle_holding("the export to run", &[EXPORT_SETTINGS_THREAD], |env| {
            !env.vm.is_exporting()
        });

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].options.format, ExportFormat::Tiff16);
}

#[test]
fn a_close_waits_for_the_write() {
    let mut rig = Rig::with_settings(|_| {});
    rig.env.settle();
    rig.choose(ExportMenuAction::Quality(75));
    let (ran, close) = waiter();

    assert!(rig.env.vm.defer_close_for_file_action());
    assert!(!rig.env.vm.when_file_action_idle(close));
    assert!(!ran.load(Ordering::SeqCst));
    rig.env.settle();

    assert!(ran.load(Ordering::SeqCst));
    let file = settings_file(&rig.env);
    assert_eq!(store_at(&file).load().expect("load").last.quality, 75);
}

#[test]
fn choices_made_during_a_write_go_into_one_next_write() {
    let mut rig = Rig::with_settings(|_| {});
    rig.env.settle();

    rig.choose(ExportMenuAction::Quality(75));
    rig.choose(ExportMenuAction::Quality(85));
    rig.choose(ExportMenuAction::Quality(100));
    assert_eq!(rig.env.runner.count_of(EXPORT_SETTINGS_THREAD), 1);
    rig.env.settle();

    let file = settings_file(&rig.env);
    assert_eq!(store_at(&file).load().expect("load").last.quality, 100);
}

#[test]
fn settings_that_cannot_be_read_are_told() {
    let mut rig = Rig::with_settings(|file| {
        std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
        std::fs::write(file, "not json").expect("a damaged export.json");
    });
    rig.env.settle();

    assert_eq!(rig.env.vm.status_text(), export_texts::settings_not_read("en"));
    assert_eq!(rig.options(), ExportOptions::default());
}

/// As a program that keeps `export.json` to itself does: the file cannot be read while this is held.
#[cfg(windows)]
fn hold_alone(file: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(file)
        .expect("hold the file")
}

#[cfg(windows)]
#[test]
fn nothing_is_exported_while_the_settings_cannot_be_read() {
    let mut rig = Rig::with_settings(stored_tiff);
    let held = hold_alone(&settings_file(&rig.env));
    rig.env.settle();
    assert_eq!(rig.env.vm.status_text(), export_texts::settings_read_again("en"));
    rig.choose(ExportMenuAction::Quality(75));
    rig.env.settle();

    rig.env.vm.export_current();
    rig.env.settle();

    assert!(rig.exporter.requests().is_empty());
    let reason = export_texts::settings_unreadable("en");
    assert!(
        rig.env.vm.status_text().contains(&reason),
        "{}",
        rig.env.vm.status_text()
    );

    drop(held);
    rig.env.vm.export_current();
    rig.env.settle();

    let requests = rig.exporter.requests();
    assert_eq!(requests.len(), 1);
    // The stored format, and what was chosen after the failed read.
    assert_eq!(requests[0].options.format, ExportFormat::Tiff16);
    assert_eq!(requests[0].options.quality, 75);
}

#[cfg(windows)]
#[test]
fn an_export_before_a_read_that_fails_writes_nothing() {
    let mut rig = Rig::with_settings(stored_tiff);
    rig.hold_settings();
    let held = hold_alone(&settings_file(&rig.env));

    rig.env.vm.export_current();
    rig.env
        .settle_holding("the export to end", &[EXPORT_SETTINGS_THREAD], |env| {
            !env.vm.is_exporting()
        });
    drop(held);

    assert!(rig.exporter.requests().is_empty());
}

#[test]
fn a_failed_write_keeps_the_choice_and_is_shown_once() {
    let mut rig = Rig::with_settings(|file| {
        std::fs::create_dir_all(file.parent().expect("folder")).expect("folder");
        std::fs::write(file, "not json").expect("a damaged export.json");
    });
    rig.env.settle();

    rig.choose(ExportMenuAction::Quality(75));
    rig.env.settle();

    let message = export_texts::settings_not_saved("en");
    assert_eq!(rig.env.vm.status_text(), message);
    assert_eq!(rig.options().quality, 75);
    rig.env.vm.set_status_text("");
    rig.choose(ExportMenuAction::Quality(85));
    rig.env.settle();
    assert_ne!(rig.env.vm.status_text(), message);
    let file = settings_file(&rig.env);
    assert_eq!(std::fs::read_to_string(file).expect("file"), "not json");
}

#[test]
fn a_preset_becomes_the_options_by_its_name_and_an_unknown_name_does_nothing() {
    let web = ExportOptions {
        format: ExportFormat::Jpeg,
        quality: 60,
        longest_side: Some(3000),
        watermark: Some(Arc::new(Watermark {
            source: WatermarkSource::Text {
                text: "Me".to_owned(),
                white: true,
                shadow: true,
            },
            anchor: WatermarkAnchor::BottomRight,
            size: 4,
            opacity: 60,
            margin: 3,
        })),
        upscale: None,
        target: Default::default(),
        sharpening: Default::default(),
        keywords_rating: false,
        keep_location: false,
    };
    let mut rig = Rig::with_settings(|file| {
        store_at(file).save_preset("Web", web.clone(), None).expect("save");
    });
    rig.env.settle();

    rig.env.vm.apply_export_preset("gone");
    assert_eq!(rig.options(), ExportOptions::default());
    rig.env.vm.apply_export_preset("web");
    rig.env.settle();

    assert_eq!(rig.options(), web);
    assert!(rig.exporter.requests().is_empty(), "nothing is exported");
    let file = settings_file(&rig.env);
    assert_eq!(store_at(&file).load().expect("load").last, web);
}

#[test]
fn a_classic_export_does_not_enlarge_and_keeps_the_stored_choice() {
    let seed = |file: &Path| {
        let changes = ExportChanges {
            upscale: Some(Some(Upscale::X4)),
            ..ExportChanges::default()
        };
        store_at(file).remember(changes).expect("seed export.json");
    };
    // One export reads the file itself, the other one after the view model did.
    for read_first in [false, true] {
        let mut rig = Rig::with_settings(seed);
        if read_first {
            rig.env.settle();
        } else {
            rig.hold_settings();
        }

        rig.env.vm.export_current();
        rig.env.settle();

        let requests = rig.exporter.requests();
        assert_eq!(requests.len(), 1, "{read_first}");
        assert_eq!(requests[0].options.upscale, None, "{read_first}");
        let stored = store_at(&settings_file(&rig.env)).load().expect("load");
        assert_eq!(stored.last.upscale, Some(Upscale::X4), "{read_first}");
    }
}

#[test]
fn a_missing_model_is_told_in_the_status() {
    let mut rig = Rig::new();
    *lock(&rig.exporter.failure) = Some(ExportFailure::Upscale(UpscaleFailure::NotInstalled));

    rig.env.vm.export_current();
    rig.env.settle();

    let reason = export_texts::upscale_not_installed("en");
    assert_eq!(
        rig.env.vm.status_text(),
        sentence(ExportText::Failed {
            file: "1.jpg",
            reason: &reason
        })
    );
}

#[test]
fn the_texts_of_the_enlargement_name_the_factor_in_both_languages() {
    for code in ["en", "vi"] {
        for upscale in Upscale::ALL {
            let factor = format!("{}x", upscale.factor());
            let running = export_texts::enlarging(code, "a.jpg", upscale, 40);
            assert!(running.contains(&factor) && running.contains("40%"), "{running}");
            let question = export_texts::enlarge_question(code, upscale);
            assert!(question.contains(&factor), "{question}");
        }
    }
    assert_ne!(export_texts::upscale_memory("en"), export_texts::upscale_memory("vi"));
}

#[test]
fn explorer_gets_the_photo_and_the_export_folder_is_offered_after_an_export() {
    let mut rig = Rig::new();
    let started = Arc::new(Mutex::new(Vec::<String>::new()));
    let seen = Arc::clone(&started);
    rig.env.vm.set_explorer_opener(Box::new(move |arguments: &str| {
        lock(&seen).push(arguments.to_owned());
        Ok(())
    }));
    let state = rig.env.vm.export_menu_state().expect("menu");
    assert!(state.explorer && !state.export_folder);

    rig.env.vm.apply_export_action(ExportMenuAction::ShowPhoto);
    let arguments = lock(&started).clone();
    assert!(
        arguments[0].starts_with("/select,\"") && arguments[0].ends_with("1.jpg\""),
        "{arguments:?}"
    );

    rig.env.vm.apply_export_action(ExportMenuAction::Run);
    rig.env.settle();
    assert!(rig.env.vm.export_menu_state().expect("menu").export_folder);
}
