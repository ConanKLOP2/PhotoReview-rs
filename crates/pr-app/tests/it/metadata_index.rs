//! Rust-only: `pr_app::coordinators::metadata_index` (plan PR L4). No C# twin. Fake source, gate and runner: no test
//! waits for time or for a thread.

use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata_index::{
    ExifReaders, IndexEvent, MetadataIndex, MetadataSource, Needs, PhotoMetadataSource, PreloadGate,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::SourceReadPriority;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::meta::{ExifMeta, FlagValue, Loaded, SearchTexts, Stars, Texts, XmpMeta};
use pr_core::metadata::{Flag, Label, LabelNames, Rating, TextField, XmpChange};
use pr_imaging::exif_summary::ExifSummary;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_test_support::TempRoot;

const BOTH: Needs = Needs { exif: true, xmp: true };
const EXIF: Needs = Needs { exif: true, xmp: false };
const XMP: Needs = Needs { exif: false, xmp: true };

/// Every read, as `exif:<photo>` or `xmp:<photo>`.
#[derive(Default)]
struct Reads(Mutex<Vec<String>>);

impl Reads {
    fn add(&self, read: String) {
        self.0.lock().expect("reads").push(read);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.0.lock().expect("reads"))
    }
}

#[derive(Default)]
struct FakeSource {
    reads: Reads,
    /// The stars on disk, when a test changed them from 2.
    disk: Mutex<Option<u8>>,
    /// How often the label names were loaded.
    name_loads: Mutex<usize>,
}

impl MetadataSource for FakeSource {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        self.reads.add(format!("exif:{photo}"));
        assert!(!photo.contains("panic"), "reader panics");
        Some(ExifMeta {
            iso: Some(100),
            ..ExifMeta::default()
        })
    }

    fn xmp_embedded(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        self.reads.add(format!("embedded:{photo}"));
        XmpMeta::default()
    }

    fn label_names(&self) -> LabelNames {
        *self.name_loads.lock().expect("loads") += 1;
        LabelNames::default()
    }

    fn xmp(&self, photo: &str, _names: &LabelNames) -> XmpMeta {
        self.reads.add(format!("xmp:{photo}"));
        XmpMeta {
            rating: Stars::from_value(i64::from(self.disk.lock().expect("disk").unwrap_or(2))),
            flag: FlagValue::Unflagged,
            label: Some("Old".to_owned()),
            ..Default::default()
        }
    }
}

/// The number of the wait to stop at, where to say so, and what to block on.
type Pause = (usize, Sender<()>, Receiver<()>);

/// Answers from a script, then "idle"; counts the waits.
#[derive(Default)]
struct FakeGate {
    script: Mutex<VecDeque<bool>>,
    waits: Mutex<usize>,
    /// Before the wait of this number: says it got there, then blocks until the test answers.
    pause: Mutex<Option<Pause>>,
}

impl PreloadGate for FakeGate {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        let wait = {
            let mut waits = self.waits.lock().expect("waits");
            *waits += 1;
            *waits
        };
        if let Some((_, reached, resume)) = self.pause.lock().expect("pause").take_if(|pause| pause.0 == wait) {
            reached.send(()).expect("reached");
            resume.recv().expect("resume");
        }
        self.script.lock().expect("script").pop_front().unwrap_or(true)
    }
}

#[derive(Default)]
struct QueuedRunner(Mutex<VecDeque<BackgroundJob>>);

impl QueuedRunner {
    fn run_all(&self) {
        loop {
            let job = self.0.lock().expect("jobs").pop_front();
            let Some(job) = job else { return };
            job();
        }
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.0.lock().expect("jobs").push_back(job);
    }
}

struct Fixture {
    source: Arc<FakeSource>,
    gate: Arc<FakeGate>,
    runner: Arc<QueuedRunner>,
    events: Arc<Mutex<Vec<IndexEvent>>>,
    index: MetadataIndex,
}

impl Fixture {
    fn new() -> Self {
        let source = Arc::new(FakeSource::default());
        let gate = Arc::new(FakeGate::default());
        let runner = Arc::new(QueuedRunner::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let index = MetadataIndex::new(source.clone(), gate.clone(), runner.clone(), move |event| {
            sink.lock().expect("events").push(event);
        });
        Self {
            source,
            gate,
            runner,
            events,
            index,
        }
    }

    /// Runs the worker and hands its reports to the index; returns how many were accepted.
    fn settle(&mut self) -> usize {
        self.runner.run_all();
        self.deliver()
    }

    fn deliver(&mut self) -> usize {
        let events = std::mem::take(&mut *self.events.lock().expect("events"));
        events
            .into_iter()
            .map(|event| usize::from(self.index.complete(event)))
            .sum()
    }

    fn rating(&self, photo: &str) -> Option<u8> {
        self.index.meta(photo).xmp.ready().map(|xmp| xmp.rating.value())
    }
}

fn stars(n: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(n).expect("0..=5"))
}

#[test]
fn nothing_is_read_until_asked_and_each_value_only_once() {
    let mut f = Fixture::new();
    f.runner.run_all();
    assert_eq!(f.source.reads.take(), Vec::<String>::new());
    assert_eq!(f.index.meta(r"C:\p\a.jpg").exif, Loaded::Pending);

    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg", r"C:\P\A.JPG"], EXIF);
    assert!(f.index.is_busy());
    // Asked again while queued: no second read.
    f.index.request([r"C:\p\a.jpg"], EXIF);
    assert_eq!(f.settle(), 2);
    assert_eq!(f.source.reads.take(), [r"exif:C:\p\a.jpg", r"exif:C:\p\b.jpg"]);
    assert!(!f.index.is_busy());

    // Known values are not read again; the missing half is.
    f.index.request([r"C:\p\a.jpg"], BOTH);
    f.settle();
    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.jpg"]);
    f.index.request([r"C:\p\a.jpg"], BOTH);
    assert_eq!(f.settle(), 0);
    assert_eq!(f.source.reads.take(), Vec::<String>::new());
}

#[test]
fn the_other_half_joins_the_waiting_photo() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.jpg"], EXIF);
    f.index.request([r"C:\p\a.jpg"], XMP);
    assert_eq!(f.settle(), 1);
    assert_eq!(f.source.reads.take(), [r"exif:C:\p\a.jpg", r"xmp:C:\p\a.jpg"]);
}

#[test]
fn a_raw_and_its_jpeg_read_their_sidecar_once() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2", r"C:\p\a.jpg"], XMP);
    assert_eq!(f.settle(), 2);
    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.cr2"]);
    assert_eq!(f.rating(r"C:\p\a.jpg"), Some(2));
}

#[test]
fn the_label_names_are_loaded_once_per_run_and_only_for_sidecars() {
    let mut f = Fixture::new();
    let loads = |f: &Fixture| *f.source.name_loads.lock().expect("loads");
    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg"], EXIF);
    f.settle();
    assert_eq!(loads(&f), 0);
    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg"], XMP);
    f.settle();
    assert_eq!(loads(&f), 1);
    // The next run sees names configured since.
    f.index.request([r"C:\p\c.jpg"], XMP);
    f.settle();
    assert_eq!(loads(&f), 2);
}

#[test]
fn the_worker_waits_for_the_preload_before_each_photo() {
    let mut f = Fixture::new();
    f.gate.script.lock().expect("script").extend([false, false, true]);
    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg"], EXIF);
    f.settle();
    // Two busy answers and one idle for the first photo, one for the second, one before ending.
    assert_eq!(*f.gate.waits.lock().expect("waits"), 5);
}

#[test]
fn a_folder_change_stops_the_reading_and_drops_old_results() {
    let mut f = Fixture::new();
    f.index.request([r"C:\old\a.jpg"], BOTH);
    f.index.reset();
    f.settle();
    assert_eq!(f.source.reads.take(), Vec::<String>::new(), "cancelled before the read");

    // Read, but delivered after the folder change.
    f.index.request([r"C:\old\a.jpg"], BOTH);
    f.runner.run_all();
    f.index.reset();
    assert_eq!(f.deliver(), 0);
    assert_eq!(f.index.meta(r"C:\old\a.jpg").xmp, Loaded::Pending);
    assert!(!f.index.is_busy());

    f.index.request([r"C:\new\b.jpg"], XMP);
    assert_eq!(f.settle(), 1);
}

#[test]
fn a_scan_never_overwrites_a_newer_rating_in_either_order() {
    let mut f = Fixture::new();
    // The key comes while the scan result is on its way.
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.runner.run_all();
    f.index.note_change(r"C:\p\a.jpg", &stars(5));
    f.deliver();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(5));
    // And after it: the newest key wins, other fields stay as read.
    f.index.note_change(r"C:\p\a.cr2", &stars(1));
    f.index.note_change(r"C:\p\a.cr2", &XmpChange::Label(None));
    let xmp = f.index.meta(r"C:\p\a.cr2").xmp.ready().cloned().expect("read");
    assert_eq!(
        (xmp.rating.value(), xmp.flag, xmp.label),
        (1, FlagValue::Unflagged, None)
    );
    // A key before the scan.
    f.index.note_change(r"C:\p\b.cr2", &XmpChange::Label(Some(Label::Red)));
    assert_eq!(
        f.index.meta(r"C:\p\b.cr2").xmp,
        Loaded::Pending,
        "the other fields are unknown"
    );
    f.index.request([r"C:\p\b.cr2"], XMP);
    f.settle();
    assert_eq!(
        f.index
            .meta(r"C:\p\b.cr2")
            .xmp
            .ready()
            .and_then(|xmp| xmp.label.clone()),
        Some("Red".to_owned())
    );
}

#[test]
fn a_removed_photo_is_not_searched_for_among_all_entries() {
    let mut f = Fixture::new();
    let others: Vec<String> = (10..210).map(|n| format!(r"C:\p\a{n}.cr2")).collect();
    f.index.request([r"C:\p\a.cr2", r"C:\p\a.jpg", r"C:\p\a.png"], BOTH);
    f.index.request(others.iter().map(String::as_str), BOTH);
    f.settle();
    let before = f.index.entries_examined();

    f.index.forget_removed(r"C:\p\a.cr2", false);

    assert_eq!(
        f.index.meta(r"C:\p\a.jpg").xmp,
        Loaded::Pending,
        "it reads the same sidecar"
    );
    assert_ne!(f.index.meta(r"C:\p\a.png").xmp, Loaded::Pending);
    assert_ne!(f.index.meta(&others[0]).xmp, Loaded::Pending);
    let looked_at = f.index.entries_examined() - before;
    assert!(looked_at <= 2, "{looked_at}");
}

#[test]
fn forgetting_many_changes_outdates_the_sidecar_of_each() {
    let mut f = Fixture::new();
    let photos = [r"C:\p\a.cr2", r"C:\p\b.cr2"];
    f.index.request(photos, BOTH);
    f.settle();
    for photo in photos {
        f.index.note_change(photo, &stars(5));
    }

    f.index
        .forget_changes(&photos.map(|photo| (photo.to_owned(), stars(5))));

    for photo in photos {
        assert_eq!(f.index.meta(photo).xmp, Loaded::Pending);
    }
}

#[test]
fn a_failed_write_is_dropped_and_the_sidecar_read_again() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2"], BOTH);
    f.settle();
    f.index.note_change(r"C:\p\a.cr2", &stars(5));
    f.source.reads.take();
    f.index.forget_change(r"C:\p\a.cr2", &stars(5));
    assert_eq!(f.index.meta(r"C:\p\a.cr2").xmp, Loaded::Pending);
    f.index.request([r"C:\p\a.cr2"], BOTH);
    f.settle();
    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.cr2"]);
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(2));
}

#[test]
fn a_failed_write_is_read_again_by_the_drain_that_already_read_the_sidecar() {
    let mut f = Fixture::new();
    let (reached_tx, reached) = channel();
    let (resume, resume_rx) = channel();
    // The worker stops after `a`, before `b`.
    *f.gate.pause.lock().expect("pause") = Some((2, reached_tx, resume_rx));
    f.index.request([r"C:\p\a.cr2", r"C:\p\b.cr2"], XMP);
    let job = f.runner.0.lock().expect("jobs").pop_front().expect("drain");
    let worker = std::thread::spawn(job);
    reached.recv().expect("paused");
    f.deliver();
    // Three stars are written, then five fail.
    *f.source.disk.lock().expect("disk") = Some(3);
    f.index.note_change(r"C:\p\a.cr2", &stars(3));
    f.index.note_change(r"C:\p\a.cr2", &stars(5));
    f.index.forget_change(r"C:\p\a.cr2", &stars(5));
    f.index.request([r"C:\p\a.cr2"], XMP);
    resume.send(()).expect("resume");
    worker.join().expect("worker");
    f.settle();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(3));
}

#[test]
fn a_report_read_before_a_failed_write_is_not_applied() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2"], BOTH);
    f.runner.run_all();
    *f.source.disk.lock().expect("disk") = Some(3);
    f.index.forget_change(r"C:\p\a.cr2", &stars(5));
    f.deliver();
    assert_eq!(f.index.meta(r"C:\p\a.cr2").xmp, Loaded::Pending);
    assert!(
        f.index.meta(r"C:\p\a.cr2").exif.ready().is_some(),
        "the EXIF still counts"
    );
    assert!(!f.index.is_busy());
    f.index.request([r"C:\p\a.cr2"], BOTH);
    f.settle();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(3));
}

#[test]
fn a_photo_still_waiting_at_a_failed_write_is_reported() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.index.forget_change(r"C:\p\a.cr2", &stars(5));
    assert!(f.index.is_busy());
    f.settle();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(2));
}

#[test]
fn a_rename_takes_the_change_with_the_raw() {
    let mut f = Fixture::new();
    f.index.note_change(r"C:\p\a.cr2", &stars(4));
    let mut renames = PathKeyMap::new();
    renames.insert(r"C:\p\a.cr2".to_owned(), r"C:\p\z.cr2".to_owned());
    f.index.retarget(&renames);
    f.index.request([r"C:\p\z.cr2"], XMP);
    f.settle();
    assert_eq!(f.rating(r"C:\p\z.cr2"), Some(4));
}

#[test]
fn a_rename_forgets_what_was_read_under_both_names_also_reports_on_their_way() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg"], BOTH);
    f.settle();
    let mut renames = PathKeyMap::new();
    renames.insert(r"C:\p\a.jpg".to_owned(), r"C:\p\c.jpg".to_owned());
    f.index.retarget(&renames);
    assert_eq!(f.index.meta(r"C:\p\a.jpg").exif, Loaded::Pending);
    assert_eq!(f.index.meta(r"C:\p\a.jpg").xmp, Loaded::Pending);

    // Read under the old name, delivered after the rename; and one that still waits.
    f.index.request([r"C:\p\d.jpg"], BOTH);
    f.runner.run_all();
    f.index.request([r"C:\p\e.jpg"], BOTH);
    let mut renames = PathKeyMap::new();
    renames.insert(r"C:\p\d.jpg".to_owned(), r"C:\p\f.jpg".to_owned());
    renames.insert(r"C:\p\e.jpg".to_owned(), r"C:\p\g.jpg".to_owned());
    f.index.retarget(&renames);
    assert_eq!(f.settle(), 0);
    assert_eq!(f.index.meta(r"C:\p\d.jpg").xmp, Loaded::Pending);
    assert!(!f.index.is_busy());
}

#[test]
fn a_panicking_reader_reports_no_exif_and_the_scan_goes_on() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\panic.jpg", r"C:\p\b.jpg"], EXIF);
    assert_eq!(f.settle(), 2);
    assert_eq!(f.index.meta(r"C:\p\panic.jpg").exif, Loaded::Ready(None));
    assert!(!f.index.is_busy());
}

/// Records the photos it opened and answers with its own ISO.
struct FakeReader {
    reads: Arc<Reads>,
    tag: &'static str,
}

impl ExifReader for FakeReader {
    fn read_exif(&self, path: &str, priority: SourceReadPriority) -> ExifRead {
        assert_eq!(priority, SourceReadPriority::Preload);
        self.reads.add(format!("{}:{path}", self.tag));
        ExifRead::Found(ExifSummary {
            camera_make: Some("Canon".to_owned()),
            camera_model: Some("Canon EOS R5".to_owned()),
            iso: Some(400),
            ..ExifSummary::default()
        })
    }
}

#[test]
fn photo_source_opens_a_photo_only_when_nothing_cached_answers() {
    let reads = Arc::new(Reads::default());
    let reader = |tag| -> Arc<dyn ExifReader> {
        Arc::new(FakeReader {
            reads: Arc::clone(&reads),
            tag,
        })
    };
    let source = PhotoMetadataSource::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(LabelNames::default),
        Box::new(|photo| match photo {
            "cached.jpg" => Some(ExifRead::Found(ExifSummary {
                iso: Some(50),
                ..ExifSummary::default()
            })),
            "none.jpg" => Some(ExifRead::Absent),
            "cut.jpg" => Some(ExifRead::Failed),
            _ => None,
        }),
        ExifReaders {
            jpeg: reader("jpeg"),
            raw: reader("raw"),
            other: reader("other"),
        },
    );
    assert_eq!(source.exif("cached.jpg").and_then(|exif| exif.iso), Some(50));
    assert_eq!(source.exif("none.jpg"), None);
    assert_eq!(reads.take(), Vec::<String>::new());

    let read = source.exif("a.JPG").expect("exif");
    assert_eq!((read.camera.as_deref(), read.iso), (Some("Canon EOS R5"), Some(400)));
    source.exif("a.cr2");
    source.exif("a.tif");
    source.exif("cut.jpg");
    assert_eq!(reads.take(), ["jpeg:a.JPG", "raw:a.cr2", "other:a.tif", "jpeg:cut.jpg"]);
}

#[test]
fn photo_source_reads_the_sidecar_with_the_configured_label_names() {
    let root = TempRoot::new("metadata-index-source");
    std::fs::write(root.join("a.cr2"), "").expect("write");
    std::fs::write(
        root.join("a.xmp"),
        concat!(
            r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">"#,
            r#"<rdf:Description xmlns:xmp="http://ns.adobe.com/xap/1.0/" xmlns:xmpDM="http://ns.adobe.com/xmp/1.0/DynamicMedia/" xmp:Rating="3" xmp:Label="Rouge" xmpDM:pick="-1">"#,
            r#"<dc:subject xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Bag><rdf:li>Hanoi</rdf:li></rdf:Bag></dc:subject>"#,
            r#"<dc:title xmlns:dc="http://purl.org/dc/elements/1.1/"><rdf:Alt><rdf:li xml:lang="x-default">Old town</rdf:li></rdf:Alt></dc:title>"#,
            "</rdf:Description>",
            "</rdf:RDF></x:xmpmeta>"
        ),
    )
    .expect("write");
    let reads = Arc::new(Reads::default());
    let reader: Arc<dyn ExifReader> = Arc::new(FakeReader { reads, tag: "any" });
    let source = PhotoMetadataSource::new(
        Arc::new(PhysicalFileSystem),
        Arc::new(|| LabelNames {
            red: "Rouge".to_owned(),
            ..LabelNames::default()
        }),
        Box::new(|_| None),
        ExifReaders {
            jpeg: reader.clone(),
            raw: reader.clone(),
            other: reader,
        },
    );
    let names = source.label_names();
    let xmp = source.xmp(root.join("a.cr2").to_str().expect("utf-8"), &names);
    assert_eq!(
        xmp,
        XmpMeta {
            rating: Stars::from_value(3),
            flag: FlagValue::Reject,
            label: Some("Rouge".to_owned()),
            keywords: ["Hanoi".to_owned()].into(),
            texts: {
                let mut texts = SearchTexts::default();
                texts.set(TextField::Title, &["Old town".to_owned()]);
                Texts::from(texts)
            },
        }
    );
    assert_eq!(
        source.xmp(root.join("lone.jpg").to_str().expect("utf-8"), &names),
        XmpMeta::default()
    );
}

/// Reads `a.cr2`, notes `change`, optionally reports it written, then reloads and reads again.
fn reread_after(change: &XmpChange, written: bool) -> XmpMeta {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.settle();
    f.index.note_change(r"C:\p\a.cr2", change);
    if written {
        f.index.settle_change(r"C:\p\a.cr2", change);
    }
    f.index.reset();
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.settle();
    f.index.meta(r"C:\p\a.cr2").xmp.ready().cloned().expect("read")
}

#[test]
fn a_reset_forgets_a_saved_rating_and_flag() {
    assert_eq!(reread_after(&stars(5), true).rating.value(), 2);
    let flag = XmpChange::Flag(Flag::Picked);
    assert_eq!(reread_after(&flag, true).flag, FlagValue::Unflagged);
}

#[test]
fn a_reset_keeps_a_rating_and_flag_whose_write_still_waits() {
    assert_eq!(reread_after(&stars(5), false).rating.value(), 5);
    let flag = XmpChange::Flag(Flag::Picked);
    assert_eq!(reread_after(&flag, false).flag, FlagValue::Pick);
}

#[test]
fn a_newer_key_after_a_saved_one_is_kept_over_a_reset() {
    let mut f = Fixture::new();
    f.index.note_change(r"C:\p\a.cr2", &stars(3));
    f.index.settle_change(r"C:\p\a.cr2", &stars(3));
    f.index.note_change(r"C:\p\a.cr2", &stars(4));
    f.index.reset();
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.settle();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(4));
}

#[test]
fn a_saved_rating_still_wins_over_a_scan_until_a_reset() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.cr2"], XMP);
    f.runner.run_all();
    f.index.note_change(r"C:\p\a.cr2", &stars(5));
    f.index.settle_change(r"C:\p\a.cr2", &stars(5));
    f.deliver();
    assert_eq!(f.rating(r"C:\p\a.cr2"), Some(5));
}

#[test]
fn a_switch_toggle_drops_what_was_read_the_old_way_and_reads_jpegs_from_themselves() {
    let mut fixture = Fixture::new();
    fixture.index.request(["a.jpg"], XMP);
    fixture.runner.run_all();
    // Toggled before the report of the old way arrives.
    fixture.index.set_embedded(true);
    let stale: Vec<IndexEvent> = fixture.events.lock().expect("events").drain(..).collect();
    for event in stale {
        fixture.index.complete(event);
    }
    assert!(matches!(fixture.index.meta("a.jpg").xmp, Loaded::Pending));
    fixture.index.request(["a.jpg"], XMP);
    fixture.runner.run_all();
    assert_eq!(fixture.source.reads.take(), ["xmp:a.jpg", "embedded:a.jpg"]);
}

#[test]
fn badges_of_jpegs_come_from_themselves_while_the_switch_is_on() {
    let mut f = Fixture::new();
    f.index.set_embedded(true);
    f.index.request_badges(["a.jpg", "b.cr3"]);

    f.settle();

    assert_eq!(f.source.reads.take(), ["embedded:a.jpg", "xmp:b.cr3"]);
}

#[test]
fn a_switch_toggle_drops_a_badge_that_was_read_the_old_way() {
    let mut f = Fixture::new();
    f.index.request_badges(["a.jpg"]);
    f.runner.run_all();
    // Toggled before the report arrives; the cells ask again at once.
    f.index.set_embedded(true);
    f.index.request_badges(["a.jpg"]);
    let stale: Vec<IndexEvent> = f.events.lock().expect("events").drain(..).collect();
    for event in stale {
        f.index.complete(event);
    }
    assert!(matches!(f.index.meta("a.jpg").xmp, Loaded::Pending));

    f.settle();

    assert_eq!(f.source.reads.take(), ["xmp:a.jpg", "embedded:a.jpg"]);
    assert!(matches!(f.index.meta("a.jpg").xmp, Loaded::Ready(_)));
}

#[test]
fn a_badge_that_waits_during_a_switch_toggle_still_counts() {
    let mut f = Fixture::new();
    f.index.request_badges(["a.jpg"]);
    f.index.set_embedded(true);

    f.settle();

    assert_eq!(f.source.reads.take(), ["embedded:a.jpg"]);
    assert!(matches!(f.index.meta("a.jpg").xmp, Loaded::Ready(_)));
}

#[test]
fn badges_arrive_under_a_preload_that_never_rests_and_do_not_count_as_busy() {
    let mut f = Fixture::new();
    f.gate.script.lock().expect("script").extend([false; 16]);
    f.index.request_badges([r"C:\p\a.jpg", r"C:\p\b.jpg"]);
    assert!(!f.index.is_busy());

    assert_eq!(f.settle(), 2);

    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.jpg", r"xmp:C:\p\b.jpg"]);
    assert_eq!(f.rating(r"C:\p\a.jpg"), Some(2));
    // One gate slice per photo, and one before the lane ends.
    assert_eq!(*f.gate.waits.lock().expect("waits"), 3);
    f.index.request_badges([r"C:\p\a.jpg"]);
    assert_eq!(f.settle(), 0, "a known value is not read again");
}

#[test]
fn a_view_read_that_starts_first_serves_the_waiting_badge() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.jpg"], XMP);
    f.index.request_badges([r"C:\p\a.jpg"]);
    assert!(f.index.is_busy());

    assert_eq!(f.settle(), 1);

    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.jpg"]);
    assert!(!f.index.is_busy());
}

#[test]
fn a_badge_is_read_ahead_of_the_view_queue_and_not_read_again() {
    let mut f = Fixture::new();
    f.index.request([r"C:\p\a.jpg", r"C:\p\b.jpg", r"C:\p\c.jpg"], XMP);
    f.index.request_badges([r"C:\p\c.jpg"]);
    // The view's job was submitted first: hold it back, as a busy preload would.
    let view = f.runner.0.lock().expect("jobs").pop_front().expect("view job");

    assert_eq!(f.settle(), 1);
    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\c.jpg"]);
    assert_eq!(f.rating(r"C:\p\c.jpg"), Some(2));
    assert_eq!(f.index.pending_count(), 2);

    view();
    assert_eq!(f.deliver(), 2);
    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\a.jpg", r"xmp:C:\p\b.jpg"]);
    assert!(!f.index.is_busy());
}

#[test]
fn a_new_badge_list_replaces_the_one_that_waits() {
    let mut f = Fixture::new();
    f.index.request_badges([r"C:\p\a.jpg", r"C:\p\b.jpg"]);
    f.index.request_badges([r"C:\p\c.jpg"]);

    f.settle();

    assert_eq!(f.source.reads.take(), [r"xmp:C:\p\c.jpg"]);
}

#[track_caller]
fn assert_pending(index: &MetadataIndex, expected: usize) {
    assert_eq!(index.pending_count(), expected);
    assert_eq!(index.is_busy(), expected > 0);
}

#[test]
fn the_pending_count_follows_every_change_of_an_entry() {
    let mut f = Fixture::new();
    assert_pending(&f.index, 0);
    f.index.request([r"C:\p\a.cr2", r"C:\p\b.cr2"], EXIF);
    assert_pending(&f.index, 2);
    f.index.request([r"C:\P\A.CR2"], EXIF);
    assert_pending(&f.index, 2);
    // The sidecar of `a` is asked before its EXIF report: that report completes only half of it.
    f.runner.run_all();
    f.index.request([r"C:\p\a.cr2"], XMP);
    assert_pending(&f.index, 2);
    f.deliver();
    assert_pending(&f.index, 1);
    f.settle();
    assert_pending(&f.index, 0);

    // A report that a failed write outdated leaves the newer request waiting.
    f.index.request([r"C:\p\c.cr2"], XMP);
    f.runner.run_all();
    f.index.forget_change(r"C:\p\c.cr2", &stars(5));
    assert_pending(&f.index, 0);
    f.index.request([r"C:\p\c.cr2"], XMP);
    f.deliver();
    assert_pending(&f.index, 1);
    f.settle();
    assert_pending(&f.index, 0);

    // A badge report serves the view's request too.
    f.index.request_badges([r"C:\p\d.cr2"]);
    assert_pending(&f.index, 0);
    f.index.request([r"C:\p\d.cr2"], XMP);
    assert_pending(&f.index, 1);
    f.runner.run_all();
    let events: Vec<IndexEvent> = f.events.lock().expect("events").drain(..).collect();
    assert_eq!(events.len(), 2, "the badge lane, then the view's");
    for event in events {
        assert!(f.index.complete(event));
        assert_pending(&f.index, 0);
    }

    f.index.request([r"C:\p\e.cr2", r"C:\p\g.cr2"], XMP);
    f.index.forget_changes(&[(r"C:\p\e.cr2".to_owned(), stars(5))]);
    assert_pending(&f.index, 2);
    f.settle();
    assert_pending(&f.index, 0);

    f.index.request([r"C:\p\h.cr2"], XMP);
    f.index.set_embedded(true);
    assert_pending(&f.index, 1);
    f.runner.run_all();
    f.index.set_embedded(false);
    assert_pending(&f.index, 0);
    f.deliver();
    assert_pending(&f.index, 0);

    f.index.request([r"C:\p\k.cr2"], BOTH);
    let mut renames = PathKeyMap::new();
    renames.insert(r"C:\p\k.cr2".to_owned(), r"C:\p\z.cr2".to_owned());
    f.index.retarget(&renames);
    assert_pending(&f.index, 0);

    f.index.request([r"C:\p\m.cr2", r"C:\p\m.jpg"], BOTH);
    assert_pending(&f.index, 2);
    f.index.forget_removed(r"C:\p\m.cr2", false);
    assert_pending(&f.index, 1);
    f.index.reset();
    assert_pending(&f.index, 0);
}

/// Whether `meta_cow` had to copy `photo`; `meta` must say the same.
fn copied(index: &MetadataIndex, photo: &str) -> bool {
    let meta = index.meta_cow(photo);
    assert_eq!(*meta, index.meta(photo), "{photo}");
    matches!(meta, Cow::Owned(_))
}

#[test]
fn meta_cow_copies_only_a_photo_this_window_changed() {
    let mut f = Fixture::new();
    let photos = [
        r"C:\p\a.jpg",
        r"C:\p\a.cr3",
        r"C:\p\b.jpg",
        r"C:\p\c.jpg",
        r"C:\p\d.jpg",
    ];
    f.index.request(photos, BOTH);
    f.index.request([r"C:\p\unread.jpg"], EXIF);
    f.settle();
    for photo in photos.into_iter().chain([r"C:\p\unread.jpg"]) {
        assert!(!copied(&f.index, photo), "{photo}");
    }
    assert_eq!(
        *f.index.meta_cow(r"C:\p\unknown.jpg"),
        f.index.meta(r"C:\p\unknown.jpg")
    );
    assert_eq!(f.index.meta_cow(r"C:\p\unknown.jpg").xmp, Loaded::Pending);

    f.index.note_change(r"C:\p\a.jpg", &stars(5));
    f.index.note_change(r"C:\p\b.jpg", &XmpChange::Flag(Flag::Rejected));
    f.index.note_change(r"C:\p\c.jpg", &XmpChange::Label(Some(Label::Red)));
    f.index.note_change(r"C:\p\d.jpg", &XmpChange::Label(None));
    f.index.note_change(r"C:\p\unread.jpg", &stars(5));

    // The RAW shares the change of its JPEG.
    for photo in [r"C:\p\a.jpg", r"C:\p\a.cr3"] {
        assert!(copied(&f.index, photo), "{photo}");
        assert_eq!(f.rating(photo), Some(5), "{photo}");
    }
    let xmp = |photo: &str| {
        assert!(copied(&f.index, photo), "{photo}");
        f.index.meta_cow(photo).xmp.ready().cloned().expect("read")
    };
    assert_eq!(xmp(r"C:\p\b.jpg").flag, FlagValue::Reject);
    let red = LabelNames::default().text_of(&Label::Red).to_owned();
    assert_eq!(xmp(r"C:\p\c.jpg").label, Some(red));
    assert_eq!(xmp(r"C:\p\d.jpg").label, None);
    // Its sidecar is not read yet: nothing to lay the change over.
    assert!(!copied(&f.index, r"C:\p\unread.jpg"));
    assert_eq!(f.index.meta_cow(r"C:\p\unread.jpg").xmp, Loaded::Pending);
}
