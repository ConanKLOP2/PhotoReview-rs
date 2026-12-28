//! Faces: grouping and the private store. Rust-only, no C# counterpart. Only files under a `TempRoot` are touched;
//! the photo folders are paths and nothing more.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::faces::cluster::{MAX_SAMPLES, People, Tag};
use pr_core::faces::store::{FaceStore, FoundFace, PhotoMove, ScannedPhoto};
use pr_core::faces::{EMBEDDING_LEN, Embedding, overlap};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, HookFileSystem, TempRoot};

const MODEL: &str = "sface-1";

/// A unit vector with cosine `cosine` to the first axis, leaning towards `axis`.
fn turned(cosine: f32, axis: usize) -> Embedding {
    let mut values = [0.0f32; EMBEDDING_LEN];
    values[0] = cosine;
    values[axis] = (1.0 - cosine * cosine).sqrt();
    Embedding::from_values(&values).expect("embedding")
}

/// Unlike every other `who`.
fn person(who: usize) -> Embedding {
    turned(0.0, who + 1)
}

fn face(x: i32, embedding: Embedding) -> FoundFace {
    FoundFace {
        rect: [x, 100, 200, 240],
        points: [[x, 100]; 5],
        embedding,
    }
}

fn stat(length: u64) -> FileStat {
    FileStat {
        length,
        last_write_utc: DateTimeUtc::from_ticks(1_000).expect("time"),
    }
}

fn scan(name: &str, faces: Vec<FoundFace>) -> ScannedPhoto {
    ScannedPhoto {
        name: name.to_owned(),
        stat: stat(10),
        model: MODEL.to_owned(),
        faces,
    }
}

struct Fixture {
    temp: TempRoot,
}

impl Fixture {
    fn new(label: &str) -> Self {
        Self {
            temp: TempRoot::new(label),
        }
    }

    fn dir(&self) -> PathBuf {
        self.temp.join("faces")
    }

    fn store(&self) -> FaceStore {
        FaceStore::new(Arc::new(PhysicalFileSystem), self.dir()).with_lock_wait(Duration::from_secs(30))
    }

    fn folder(&self, name: &str) -> String {
        self.temp.join(name).to_string_lossy().into_owned()
    }

    /// A store over a fake disk whose writes can be made to fail. The lock files are real, so their folder is made.
    fn hooked(&self) -> (Arc<HookFileSystem>, FaceStore) {
        std::fs::create_dir_all(self.dir()).expect("dir");
        let files = Arc::new(HookFileSystem::new(Arc::new(FakeFileSystem::new())));
        let store = FaceStore::new(files.clone(), self.dir());
        (files, store)
    }

    fn enabled(&self) -> (FaceStore, u64) {
        let store = self.store();
        let epoch = store.enable(1).expect("enable").expect("epoch");
        (store, epoch)
    }

    /// Every file of the store but the locks and `faces.json`.
    fn shards(&self) -> Vec<String> {
        std::fs::read_dir(self.dir())
            .expect("dir")
            .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
            .filter(|name| name != "faces.json" && !name.ends_with(".lock"))
            .collect()
    }
}

fn tags_of(store: &FaceStore, folder: &str, name: &str) -> Vec<Tag> {
    store
        .folder(folder)
        .expect("folder")
        .into_iter()
        .find(|photo| photo.name == name)
        .expect("record")
        .faces
        .into_iter()
        .map(|face| face.tag)
        .collect()
}

#[test]
fn embedding_is_stored_as_base64_of_its_bytes() {
    let embedding = turned(0.5, 1);
    let text = serde_json::to_string(&embedding).expect("json");
    // 172 characters of base64 and two quotes.
    assert_eq!(text.len(), 174);
    assert_eq!(serde_json::from_str::<Embedding>(&text).expect("back"), embedding);
    assert!(serde_json::from_str::<Embedding>("\"AAAA\"").is_err());
    assert!((turned(1.0, 1).cosine(&embedding) - 0.4983).abs() < 0.001);
    assert_eq!(person(0).cosine(&person(1)), 0.0);
}

#[test]
fn embedding_refuses_unusable_values() {
    assert_eq!(Embedding::from_values(&[0.0; EMBEDDING_LEN]), None);
    assert_eq!(Embedding::from_values(&[1.0; 3]), None);
    let mut values = [1.0f32; EMBEDDING_LEN];
    values[7] = f32::NAN;
    assert_eq!(Embedding::from_values(&values), None);
}

#[test]
fn overlap_of_boxes() {
    assert_eq!(overlap([0.0, 0.0, 10.0, 10.0], [0.0, 0.0, 10.0, 10.0]), 1.0);
    assert_eq!(overlap([0.0, 0.0, 10.0, 10.0], [20.0, 0.0, 10.0, 10.0]), 0.0);
    assert!((overlap([0.0, 0.0, 10.0, 10.0], [5.0, 0.0, 10.0, 10.0]) - 1.0 / 3.0).abs() < 1e-6);
}

#[test]
fn a_face_joins_the_nearest_person_at_the_threshold_and_of_its_model_only() {
    let mut people = People::default();
    let mut place = |embedding: Embedding, model: &str| {
        let mut tag = Tag::default();
        people.place(&embedding, model, &mut tag);
        tag.person.expect("person")
    };
    let first = place(turned(1.0, 1), MODEL);
    // Stored cosine 0.3727.
    assert_eq!(place(turned(0.37, 1), MODEL), first);
    // Stored cosine 0.3471 to the first and far less to the second sample.
    assert_ne!(place(turned(0.35, 2), MODEL), first);
    assert_ne!(place(turned(1.0, 1), "another"), first);
    assert_eq!(people.all().len(), 3);
}

#[test]
fn samples_are_limited_and_hand_ones_come_first() {
    let mut people = People::default();
    let mut tags = vec![Tag::default(); MAX_SAMPLES + 2];
    for tag in &mut tags {
        people.place(&person(0), MODEL, tag);
    }
    let id = tags[0].person.expect("person");
    assert_eq!(people.get(id).expect("person").samples.len(), MAX_SAMPLES);

    let mut tag = tags[0].clone();
    assert!(people.assign(&person(1), MODEL, &mut tag, Some(id)));
    let samples = &people.get(id).expect("person").samples;
    assert_eq!(samples.len(), MAX_SAMPLES);
    assert!(samples[0].by_hand);
    assert_eq!(samples[0].embedding, person(1));
    assert!(!samples[1].by_hand);
}

#[test]
fn a_hand_assignment_stays_and_a_refused_person_is_not_given_again() {
    let mut people = People::default();
    let mut tag = Tag::default();
    people.place(&person(0), MODEL, &mut tag);
    let first = tag.person.expect("person");
    assert!(people.assign(&person(0), MODEL, &mut tag, None));
    let chosen = tag.person.expect("person");
    assert_ne!(chosen, first);
    people.place(&person(0), MODEL, &mut tag);
    assert_eq!(tag.person, Some(chosen));
    assert!(!people.assign(&person(0), MODEL, &mut tag, Some(999)));

    // Another face gives the person a sample that the refused one would match.
    let mut other = Tag::default();
    assert!(people.assign(&person(0), MODEL, &mut other, Some(chosen)));
    assert!(people.reject(&person(0), MODEL, &mut tag));
    assert_eq!((tag.person, tag.by_hand, tag.not.clone()), (None, false, vec![chosen]));
    people.place(&person(0), MODEL, &mut tag);
    assert_ne!(tag.person, Some(chosen));
    assert!(tag.person.is_some());
}

#[test]
fn merged_and_deleted_persons_never_give_their_id_again() {
    let mut people = People::default();
    let mut tags = [Tag::default(), Tag::default()];
    people.place(&person(0), MODEL, &mut tags[0]);
    people.place(&person(1), MODEL, &mut tags[1]);
    let [first, second] = [tags[0].person.expect("first"), tags[1].person.expect("second")];
    assert!(people.rename(second, " Lan "));
    assert!(people.merge(first, second));
    assert!(!people.merge(first, second));
    let merged = people.get(second).expect("alias");
    assert_eq!(
        (merged.id, merged.name.as_str(), merged.samples.len()),
        (first, "Lan", 2)
    );

    assert!(people.delete(first));
    assert!(people.get(second).is_none());
    let mut tag = Tag::default();
    people.place(&person(0), MODEL, &mut tag);
    assert!(tag.person.expect("new") > second);
}

/// After a change of model, merging must not cut away the only samples of either model, whichever way round.
#[test]
fn a_merge_leaves_every_model_its_samples() {
    const NEW_MODEL: &str = "sface-2";
    // Samples of the old and the new model, whether the old ones are by hand, which side stays, and what is left.
    let cases = [
        (MAX_SAMPLES, 1, false, true, (7, 1)),
        (MAX_SAMPLES, 1, true, true, (7, 1)),
        (MAX_SAMPLES, MAX_SAMPLES, false, false, (4, 4)),
        (1, MAX_SAMPLES, false, false, (1, 7)),
    ];
    for (old, new, by_hand, old_stays, left) in cases {
        let mut people = People::default();
        let mut make = |model: &str, count: usize, by_hand: bool| {
            let mut id = None;
            for _ in 0..count {
                let mut tag = Tag::default();
                if by_hand {
                    assert!(people.assign(&person(0), model, &mut tag, id));
                } else {
                    people.place(&person(0), model, &mut tag);
                }
                id = tag.person;
            }
            id.expect("person")
        };
        let first = make(MODEL, old, by_hand);
        let second = make(NEW_MODEL, new, false);
        let (into, from) = if old_stays { (first, second) } else { (second, first) };
        assert!(people.merge(into, from));
        let samples = &people.get(into).expect("person").samples;
        let of = |model: &str| samples.iter().filter(|sample| sample.model == model).count();
        assert_eq!((of(MODEL), of(NEW_MODEL)), left);
        // Each model on a copy: a new sample of one model may rightly push out the last one of the other.
        for model in [MODEL, NEW_MODEL] {
            let mut tag = Tag::default();
            people.clone().place(&person(0), model, &mut tag);
            assert_eq!(tag.person, Some(into));
        }
    }
}

#[test]
fn without_consent_nothing_is_written_and_no_folder_is_made() {
    let fixture = Fixture::new("faces-off");
    let store = fixture.store();
    let folder = fixture.folder("a");
    assert!(!store.state().expect("state").enabled);
    assert_eq!(store.enable(0).expect("enable"), None);
    assert!(
        !store
            .record_scans(0, &folder, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    let moves = [PhotoMove {
        from_folder: folder.clone(),
        from_name: "1.jpg".into(),
        to_folder: fixture.folder("b"),
        to_name: "1.jpg".into(),
    }];
    assert_eq!(store.apply_moves(0, &moves).expect("moves"), 0);
    assert_eq!(store.prune(0, &folder, Some(&[])).expect("prune"), 0);
    store.disable().expect("disable");
    assert!(store.delete_all().expect("delete").is_empty());
    assert!(store.folder(&folder).expect("folder").is_empty());
    assert!(!fixture.dir().exists());
}

#[test]
fn a_disabled_store_keeps_what_it_has_and_takes_nothing() {
    let fixture = Fixture::new("faces-disabled");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    store.disable().expect("disable");
    assert!(
        !store
            .record_scans(epoch, &folder, vec![scan("2.jpg", Vec::new())])
            .expect("record")
    );
    assert_eq!(store.folder(&folder).expect("folder").len(), 1);
}

/// A rating written into a JPEG gives the file a new size and time.
#[test]
fn a_changed_file_keeps_who_its_faces_are() {
    let fixture = Fixture::new("faces-rescan");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let found = vec![face(0, person(0)), face(600, person(1))];
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", found.clone())])
            .expect("record")
    );
    let named = tags_of(&store, &folder, "1.jpg")[0].person.expect("person");
    assert!(store.rename_person(epoch, named, "Lan").expect("rename"));
    assert!(
        store
            .assign(epoch, &folder, "1.jpg", found[0].rect, Some(named))
            .expect("assign")
    );
    let before = tags_of(&store, &folder, "1.jpg");

    let record = store.folder(&folder).expect("folder").remove(0);
    assert!(record.is_current(stat(10), MODEL));
    assert!(!record.is_current(stat(11), MODEL));
    assert!(!record.is_current(stat(10), "another"));

    let mut again = scan("1.jpg", vec![face(605, person(1)), face(4, person(0))]);
    again.stat = stat(11);
    assert!(store.record_scans(epoch, &folder, vec![again]).expect("record"));
    let records = store.folder(&folder).expect("folder");
    assert_eq!(records.len(), 1);
    assert!(records[0].is_current(stat(11), MODEL));
    assert_eq!(
        tags_of(&store, &folder, "1.jpg"),
        vec![before[1].clone(), before[0].clone()]
    );
    let people = store.people().expect("people");
    assert_eq!(people.len(), 2);
    assert_eq!(people[0].name, "Lan");
}

#[test]
fn another_face_at_the_same_place_takes_nothing_over() {
    let fixture = Fixture::new("faces-replaced");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let found = face(0, person(0));
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![found.clone()])])
            .expect("record")
    );
    assert!(store.assign(epoch, &folder, "1.jpg", found.rect, None).expect("assign"));
    let before = tags_of(&store, &folder, "1.jpg")[0].person;
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![face(0, person(1))])])
            .expect("record")
    );
    let after = &tags_of(&store, &folder, "1.jpg")[0];
    assert!(!after.by_hand);
    assert_ne!(after.person, before);
}

#[test]
fn records_follow_moves_and_renames_once() {
    let fixture = Fixture::new("faces-moves");
    let (store, epoch) = fixture.enabled();
    let (a, b) = (fixture.folder("a"), fixture.folder("b"));
    assert!(
        store
            .record_scans(epoch, &a, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    let who = tags_of(&store, &a, "1.jpg")[0].person.expect("person");
    let step = |from: &str, from_name: &str, to: &str, to_name: &str| PhotoMove {
        from_folder: from.to_owned(),
        from_name: from_name.to_owned(),
        to_folder: to.to_owned(),
        to_name: to_name.to_owned(),
    };
    let moves = [step(&a, "1.jpg", &a, "2.jpg"), step(&a, "2.jpg", &b, "3.jpg")];
    assert_eq!(store.apply_moves(epoch, &moves).expect("moves"), 2);
    assert_eq!(store.apply_moves(epoch, &moves).expect("again"), 0);
    assert!(store.folder(&a).expect("a").is_empty());
    assert_eq!(store.folder(&b).expect("b")[0].name, "3.jpg");
    assert_eq!(store.photos_of(who).expect("photos"), vec![(b, "3.jpg".to_owned())]);
    assert_eq!(fixture.shards().len(), 1);
}

#[test]
fn a_folder_that_cannot_be_listed_loses_no_record() {
    let fixture = Fixture::new("faces-prune");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("unplugged");
    let scans = vec![scan("1.jpg", Vec::new()), scan("2.jpg", Vec::new())];
    assert!(store.record_scans(epoch, &folder, scans).expect("record"));
    assert_eq!(store.prune(epoch, &folder, None).expect("prune"), 0);
    assert_eq!(store.folder(&folder).expect("folder").len(), 2);
    let listed = ["1.JPG".to_owned()];
    assert_eq!(store.prune(epoch, &folder, Some(&listed)).expect("prune"), 1);
    assert_eq!(store.folder(&folder).expect("folder")[0].name, "1.jpg");
}

#[test]
fn delete_all_wipes_and_ends_the_epoch() {
    let fixture = Fixture::new("faces-delete");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    assert!(store.delete_all().expect("delete").is_empty());
    let state = store.state().expect("state");
    assert_eq!((state.enabled, state.consent_version), (false, 0));
    assert!(state.epoch > epoch);
    assert!(store.people().expect("people").is_empty());
    assert!(fixture.shards().is_empty());

    let again = store.enable(1).expect("enable").expect("epoch");
    assert_eq!(again, state.epoch);
    assert!(
        !store
            .record_scans(epoch, &folder, vec![scan("1.jpg", Vec::new())])
            .expect("old job")
    );
    assert!(fixture.shards().is_empty());
}

#[test]
fn delete_all_holds_against_a_scan_of_another_window() {
    let fixture = Fixture::new("faces-race");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let (other, path) = (fixture.store(), folder.clone());
    let (started, first_write) = mpsc::channel();
    let scanner = thread::spawn(move || {
        // Bounded, so that the deleting store gets the lock at the latest at the end.
        for index in 0..200 {
            let found = scan(&format!("{index}.jpg"), vec![face(0, person(0))]);
            if !other.record_scans(epoch, &path, vec![found]).expect("record") {
                break;
            }
            if index == 0 {
                started.send(()).expect("send");
            }
        }
    });
    first_write.recv_timeout(Duration::from_secs(30)).expect("first write");
    assert!(store.delete_all().expect("delete").is_empty());
    scanner.join().expect("scanner");
    assert!(fixture.shards().is_empty());
    assert!(store.folder(&folder).expect("folder").is_empty());
}

#[cfg(windows)]
#[test]
fn a_shard_that_could_not_be_deleted_is_reported_and_never_read_again() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new("faces-held");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    let shard = fixture.dir().join(&fixture.shards()[0]);
    let held = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&shard)
        .expect("hold");
    assert_eq!(store.delete_all().expect("delete").len(), 1);
    drop(held);
    store.enable(1).expect("enable");
    assert!(store.folder(&folder).expect("folder").is_empty());
}

#[test]
fn a_damaged_index_takes_no_write_and_can_still_be_wiped() {
    let fixture = Fixture::new("faces-damaged");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    assert!(
        store
            .record_scans(epoch, &folder, vec![scan("1.jpg", vec![face(0, person(0))])])
            .expect("record")
    );
    std::fs::write(fixture.dir().join("faces.json"), "nonsense").expect("damage");
    assert!(matches!(
        store.record_scans(epoch, &folder, Vec::new()),
        Err(StoreError::Damaged)
    ));
    assert!(store.delete_all().expect("delete").is_empty());
    assert!(!store.state().expect("state").enabled);
    assert!(fixture.shards().is_empty());
}

#[test]
fn a_shard_over_the_limit_is_not_written() {
    let fixture = Fixture::new("faces-limit");
    let (store, epoch) = fixture.enabled();
    let store = store.with_max_bytes(2_000);
    let folder = fixture.folder("a");
    let found = (0..20).map(|index| face(index * 300, person(0))).collect();
    assert!(matches!(
        store.record_scans(epoch, &folder, vec![scan("1.jpg", found)]),
        Err(StoreError::TooLarge)
    ));
    assert!(fixture.shards().is_empty());
}

#[test]
fn thirty_thousand_faces_fit_in_one_shard() {
    let fixture = Fixture::new("faces-many");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let scans = (0..300)
        .map(|photo| {
            let found = (0..100)
                .map(|index| face(index * 300, person(index as usize % 3)))
                .collect();
            scan(&format!("IMG_{photo:05}.jpg"), found)
        })
        .collect();
    assert!(store.record_scans(epoch, &folder, scans).expect("record"));
    let records = store.folder(&folder).expect("folder");
    assert_eq!(records.iter().map(|photo| photo.faces.len()).sum::<usize>(), 30_000);
    let shard = fixture.dir().join(&fixture.shards()[0]);
    assert!(std::fs::metadata(shard).expect("shard").len() < 16 * 1024 * 1024);
    let people = store.people().expect("people");
    assert_eq!(people.len(), 3);
    assert_eq!(store.photos_of(people[0].id).expect("photos").len(), 300);
}

#[test]
fn delete_all_deletes_the_faces_when_the_index_cannot_be_written() {
    let fixture = Fixture::new("faces-full");
    let (files, store) = fixture.hooked();
    let epoch = store.enable(1).expect("enable").expect("epoch");
    let folder = fixture.folder("a");
    let found = vec![scan("1.jpg", vec![face(0, person(0))])];
    assert!(store.record_scans(epoch, &folder, found).expect("record"));
    files.set_write_hook(Some(Arc::new(|path: &Path| {
        path.ends_with("faces.json").then(|| io::Error::other("full"))
    })));
    assert!(matches!(store.delete_all(), Err(StoreError::Io(_))));
    assert!(
        files
            .enumerate_files(&fixture.dir(), "*.json")
            .expect("list")
            .is_empty()
    );
    assert!(!store.state().expect("state").enabled);

    // The epoch of the job from before does not come back with a new faces.json.
    files.set_write_hook(None);
    assert_ne!(store.enable(1).expect("enable"), Some(epoch));
    assert!(!store.record_scans(epoch, &folder, Vec::new()).expect("old job"));
}

/// A full disk: there is room again once the faces are gone.
#[test]
fn delete_all_writes_the_index_again_after_making_room() {
    let fixture = Fixture::new("faces-room");
    let (files, store) = fixture.hooked();
    let epoch = store.enable(1).expect("enable").expect("epoch");
    let writes = AtomicUsize::new(0);
    files.set_write_hook(Some(Arc::new(move |_: &Path| {
        (writes.fetch_add(1, Ordering::SeqCst) == 0).then(|| io::Error::other("full"))
    })));
    assert!(store.delete_all().expect("delete").is_empty());
    let state = store.state().expect("state");
    assert!(!state.enabled);
    assert!(state.epoch > epoch);
}

#[test]
fn a_renumbering_that_stopped_goes_on_without_losing_a_record() {
    let fixture = Fixture::new("faces-renumber");
    let (files, store) = fixture.hooked();
    let epoch = store.enable(1).expect("enable").expect("epoch");
    let folder = fixture.folder("a");
    let scans = [1, 2, 5]
        .map(|number| scan(&format!("{number}.jpg"), vec![face(0, person(number))]))
        .into();
    assert!(store.record_scans(epoch, &folder, scans).expect("record"));
    let who = |name: &str| tags_of(&store, &folder, name)[0].person.expect("person");
    let [one, two, five] = ["1.jpg", "2.jpg", "5.jpg"].map(who);
    let step = |from: &str, to: &str| PhotoMove {
        from_folder: folder.clone(),
        from_name: from.to_owned(),
        to_folder: folder.clone(),
        to_name: to.to_owned(),
    };
    let moves = [step("2.jpg", "3.jpg"), step("1.jpg", "2.jpg"), step("5.jpg", "6.jpg")];
    let writes = AtomicUsize::new(0);
    files.set_write_hook(Some(Arc::new(move |_: &Path| {
        (writes.fetch_add(1, Ordering::SeqCst) == 2).then(|| io::Error::other("full"))
    })));
    let stopped = store.apply_moves(epoch, &moves).expect_err("third step");
    assert_eq!(stopped.done, 2);
    files.set_write_hook(None);
    assert_eq!(store.apply_moves(epoch, &moves[stopped.done..]).expect("rest"), 1);
    assert_eq!([who("2.jpg"), who("3.jpg"), who("6.jpg")], [one, two, five]);
    assert_eq!(store.folder(&folder).expect("folder").len(), 3);
}

#[test]
fn a_rescanned_face_renews_its_sample() {
    let fixture = Fixture::new("faces-renew");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let found = face(0, person(0));
    let first = vec![scan("1.jpg", vec![found.clone()])];
    assert!(store.record_scans(epoch, &folder, first).expect("record"));
    assert!(store.assign(epoch, &folder, "1.jpg", found.rect, None).expect("assign"));
    let chosen = tags_of(&store, &folder, "1.jpg")[0].person.expect("person");

    let mut values = [0.0f32; EMBEDDING_LEN];
    values[1] = 1.0;
    values[40] = 0.1;
    let cropped = face(0, Embedding::from_values(&values).expect("embedding"));
    let again = vec![scan("1.jpg", vec![cropped.clone()])];
    assert!(store.record_scans(epoch, &folder, again).expect("record"));
    let samples = |store: &FaceStore| {
        let people = store.people().expect("people");
        let held = people.into_iter().find(|person| person.id == chosen);
        held.expect("chosen").samples
    };
    assert_eq!(samples(&store).len(), 1);
    assert_eq!(samples(&store)[0].embedding, cropped.embedding);
    assert!(samples(&store)[0].by_hand);
    assert!(store.reject(epoch, &folder, "1.jpg", cropped.rect).expect("reject"));
    assert!(samples(&store).is_empty());
}

#[test]
fn a_new_model_still_knows_the_people_of_the_old_one() {
    let fixture = Fixture::new("faces-model");
    let (store, epoch) = fixture.enabled();
    let folder = fixture.folder("a");
    let scans = (0..MAX_SAMPLES)
        .map(|photo| scan(&format!("{photo}.jpg"), vec![face(0, person(0))]))
        .collect();
    assert!(store.record_scans(epoch, &folder, scans).expect("record"));
    let known = tags_of(&store, &folder, "0.jpg")[0].person.expect("person");

    let with_new_model = |name: &str| {
        let mut found = scan(name, vec![face(0, person(10))]);
        found.model = "sface-2".to_owned();
        found
    };
    let again = vec![with_new_model("0.jpg")];
    assert!(store.record_scans(epoch, &folder, again).expect("record"));
    let later = vec![with_new_model("new.jpg")];
    assert!(store.record_scans(epoch, &folder, later).expect("record"));
    assert_eq!(tags_of(&store, &folder, "new.jpg")[0].person, Some(known));
    let people = store.people().expect("people");
    assert_eq!(people.len(), 1);
    assert_eq!(people[0].samples.len(), MAX_SAMPLES);
}
