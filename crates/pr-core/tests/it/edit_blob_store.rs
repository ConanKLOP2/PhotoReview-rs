//! The pictures that belong to edits: on a real folder under a `TempRoot`, and on fakes for the failures. Rust-only.

use std::fs;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::{
    Blob, BlobKey, BlobKind, BlobShape, BlobStore, GetError, MAX_BASE_BYTES, MAX_BLOB_SIDE, MAX_MASK_BYTES,
    MAX_PATCH_BYTES, PutError,
};
use pr_core::edit::local_store::LocalsKey;
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, FsOp, TempRoot};

fn shape(width: u32, height: u32) -> BlobShape {
    BlobShape {
        width,
        height,
        source_width: width * 100,
        source_height: height * 100,
    }
}

fn mask(width: u32, height: u32, pixels: Vec<u8>) -> Blob {
    Blob {
        kind: BlobKind::Mask,
        shape: shape(width, height),
        pixels,
    }
}

/// 6x2: a run, literals, and pairs that are too short to be a run.
fn small_mask() -> Blob {
    mask(6, 2, vec![0, 0, 0, 0, 7, 9, 5, 5, 6, 6, 255, 255])
}

/// The stored bytes of [`small_mask`].
fn small_mask_file() -> Vec<u8> {
    let mut file = header(1, 6, 2, 12);
    file[16..20].copy_from_slice(&600u32.to_le_bytes());
    file[20..24].copy_from_slice(&200u32.to_le_bytes());
    file.extend_from_slice(&[129, 0, 1, 7, 9, 5, 5, 5, 6, 6, 255, 255]);
    file
}

fn header(tag: u8, width: u32, height: u32, payload_len: u64) -> Vec<u8> {
    let mut bytes = b"PRBL".to_vec();
    bytes.extend_from_slice(&[1, tag, 0, 0]);
    for number in [width, height, 1, 1] {
        bytes.extend_from_slice(&number.to_le_bytes());
    }
    bytes.extend_from_slice(&payload_len.to_le_bytes());
    bytes
}

fn folder() -> PathBuf {
    PathBuf::from(r"C:\data\edit-blobs")
}

fn fake() -> (Arc<FakeFileSystem>, BlobStore) {
    let disk = Arc::new(FakeFileSystem::new());
    let store = BlobStore::new(Arc::clone(&disk) as _, folder());
    (disk, store)
}

fn real(root: &TempRoot) -> BlobStore {
    BlobStore::new(Arc::new(PhysicalFileSystem), root.path().join("edit-blobs"))
}

fn file_count(root: &TempRoot) -> usize {
    fs::read_dir(root.path().join("edit-blobs")).expect("list").count()
}

fn key_of(bytes: &[u8]) -> BlobKey {
    BlobKey::parse(&LocalsKey::of(bytes).to_hex()).expect("key")
}

/// Puts `bytes` under their own name, as a file of another build would lie there.
fn plant(disk: &FakeFileSystem, store: &BlobStore, bytes: &[u8]) -> BlobKey {
    let key = key_of(bytes);
    disk.add_file(store.path(key), bytes);
    key
}

struct Broken;

impl Read for Broken {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::BrokenPipe))
    }
}

#[test]
fn a_mask_is_stored_in_this_form_under_the_hash_of_its_bytes() {
    let root = TempRoot::new("blob-mask");
    let store = real(&root);
    let key = store.put(&small_mask()).expect("put");
    assert_eq!(
        key.to_hex(),
        "e261a3840ff8d69dccc3d395bf182cc3e6cb865108572ee8fd289c151e0c3f14"
    );
    assert_eq!(BlobKey::parse(&key.to_hex()), Some(key));
    let path = store.path(key);
    assert!(path.ends_with(format!("edit-blobs/{}.blob", key.to_hex())));
    assert_eq!(fs::read(path).expect("file"), small_mask_file());
    assert_eq!(store.get(key).expect("get"), small_mask());
}

#[test]
fn long_runs_and_the_largest_mask_come_back_within_the_limit() {
    let (disk, store) = fake();
    let run = mask(200, 1, vec![200; 200]);
    let key = store.put(&run).expect("put");
    assert_eq!(
        disk.file_content(store.path(key)).expect("file")[32..],
        [255, 200, 195, 200]
    );
    assert_eq!(store.get(key).expect("get"), run);

    // No two neighbours alike: the form that grows the most.
    let side = MAX_BLOB_SIDE;
    let alternating = (0..side * side).map(|at| if at % 2 == 0 { 0 } else { 255 }).collect();
    let worst = mask(side, side, alternating);
    let key = store.put(&worst).expect("put");
    assert!(disk.peek_stat(store.path(key)).expect("stat").length <= MAX_MASK_BYTES);
    assert_eq!(store.get(key).expect("get"), worst);
}

#[test]
fn a_patch_comes_back_as_it_was() {
    let root = TempRoot::new("blob-patch");
    let store = real(&root);
    let patch = Blob {
        kind: BlobKind::Patch,
        shape: shape(3, 2),
        pixels: (0..24).collect(),
    };
    let key = store.put(&patch).expect("put");
    assert_eq!(store.get(key).expect("get"), patch);
}

#[test]
fn a_base_picture_is_stored_and_read_in_chunks() {
    let root = TempRoot::new("blob-base");
    let store = real(&root);
    let content: Vec<u8> = (0..200_000u32).map(|at| (at % 251) as u8).collect();
    let length = content.len() as u64;
    let key = store
        .put_base(shape(400, 500), length, &mut content.as_slice())
        .expect("put");
    let file = fs::read(store.path(key)).expect("file");
    assert_eq!(key, key_of(&file));
    assert_eq!(file[32..], content);

    let mut read = Vec::new();
    assert_eq!(store.get_base(key, &mut read).expect("get"), shape(400, 500));
    assert_eq!(read, content);
    assert_eq!(
        store
            .put_base(shape(400, 500), length, &mut content.as_slice())
            .expect("again"),
        key
    );
    assert_eq!(file_count(&root), 1);
}

#[test]
fn each_kind_is_read_only_as_itself() {
    let (_, store) = fake();
    let base = store.put_base(shape(1, 1), 3, &mut &b"abc"[..]).expect("base");
    let small = store.put(&small_mask()).expect("mask");
    let result = store.get(base);
    assert!(matches!(result, Err(GetError::Unreadable)), "{result:?}");
    let mut sink = Vec::new();
    let result = store.get_base(small, &mut sink);
    assert!(matches!(result, Err(GetError::Unreadable)), "{result:?}");
    assert!(sink.is_empty());
}

#[test]
fn the_same_content_is_one_file_and_is_written_once() {
    let (disk, store) = fake();
    let key = store.put(&small_mask()).expect("put");
    assert_eq!(store.put(&small_mask()).expect("put"), key);
    assert_eq!(disk.count(FsOp::OpenAppend), 1);
    assert_eq!(disk.all_files(), [store.path(key)]);
}

#[test]
fn a_truncated_or_changed_file_is_damaged_and_put_replaces_it() {
    let root = TempRoot::new("blob-damaged");
    let store = real(&root);
    let key = store.put(&small_mask()).expect("put");
    let whole = fs::read(store.path(key)).expect("file");
    let mut changed = whole.clone();
    *changed.last_mut().expect("byte") ^= 1;
    let mut longer = whole.clone();
    longer.push(0);
    for damaged in [
        whole[..whole.len() - 1].to_vec(),
        whole[..10].to_vec(),
        Vec::new(),
        changed,
        longer,
    ] {
        fs::write(store.path(key), &damaged).expect("damage");
        let result = store.get(key);
        assert!(matches!(result, Err(GetError::Damaged)), "{result:?}");
        assert_eq!(store.put(&small_mask()).expect("put again"), key);
        assert_eq!(store.get(key).expect("get"), small_mask());
    }
    assert_eq!(file_count(&root), 1);
}

#[test]
fn intact_bytes_this_build_does_not_write_are_unreadable_whatever_sizes_they_state() {
    let (disk, store) = fake();
    let side = MAX_BLOB_SIDE;
    let with = |mut bytes: Vec<u8>, payload: &[u8]| {
        bytes.extend_from_slice(payload);
        bytes
    };
    let mut newer = small_mask_file();
    newer[4] = 2;
    let mut reserved = small_mask_file();
    reserved[6] = 1;
    let mut magic = small_mask_file();
    magic[0] = b'X';
    let mut no_source = small_mask_file();
    no_source[16..20].fill(0);
    // One mask row of `side + 1` pixels (15 runs of 130 and one of 99), as many rows of one pixel, and a patch that wide.
    let mut wide = [255, 7].repeat(15);
    wide.extend_from_slice(&[224, 7]);
    let tall = [0, 0].repeat(side as usize + 1);
    let patch = vec![0; 4 * (side as usize + 1)];
    let cases = [
        Vec::new(),
        b"PRBL".to_vec(),
        newer,
        reserved,
        magic,
        no_source,
        with(header(9, 1, 1, 2), &[0, 0]),
        header(1, u32::MAX, u32::MAX, u64::MAX),
        header(2, u32::MAX, u32::MAX, u64::MAX),
        header(3, u32::MAX, u32::MAX, u64::MAX),
        // Sides over the limit: only the limit refuses these, their payloads are complete.
        with(header(1, side + 1, 1, wide.len() as u64), &wide),
        with(header(1, 1, side + 1, tall.len() as u64), &tall),
        with(header(2, side + 1, 1, patch.len() as u64), &patch),
        // Without the limit, decoding this would reserve its area.
        with(header(1, u32::MAX, u32::MAX, 2), &[0, 0]),
        with(header(1, 0, 1, 0), &[]),
        // A payload shorter and longer than stated.
        with(header(1, 1, 1, 3), &[0, 0]),
        with(header(1, 1, 1, 1), &[0, 0]),
        // Mask rows: one missing, a run over the end of one, cut inside literals or before the byte of a run,
        // bytes left over.
        with(header(1, 2, 2, 3), &[1, 0, 0]),
        with(header(1, 2, 1, 2), &[128, 5]),
        with(header(1, 4, 1, 3), &[3, 0, 0]),
        with(header(1, 3, 1, 1), &[128]),
        with(header(1, 1, 1, 4), &[0, 0, 0, 0]),
        // A patch of another length than its sides.
        with(header(2, 2, 1, 4), &[0; 4]),
    ];
    for (index, bytes) in cases.iter().enumerate() {
        let key = plant(&disk, &store, bytes);
        let result = store.get(key);
        assert!(matches!(result, Err(GetError::Unreadable)), "{index}: {result:?}");
    }
}

#[test]
fn a_file_over_the_limit_of_its_kind_is_damaged() {
    let (disk, store) = fake();
    for (tag, limit) in [(1, MAX_MASK_BYTES), (2, MAX_PATCH_BYTES)] {
        let mut bytes = header(tag, 1, 1, 4);
        bytes.resize(usize::try_from(limit).expect("fits") + 1, 0);
        let key = plant(&disk, &store, &bytes);
        let result = store.get(key);
        assert!(matches!(result, Err(GetError::Damaged)), "{tag}: {result:?}");
    }
}

#[test]
fn content_without_a_stored_form_touches_nothing() {
    let (disk, store) = fake();
    let side = MAX_BLOB_SIDE;
    let mut no_source = small_mask();
    no_source.shape.source_height = 0;
    let patch = |width: u32, pixels: usize| Blob {
        kind: BlobKind::Patch,
        shape: shape(width, 1),
        pixels: vec![0; pixels],
    };
    for blob in [
        mask(0, 1, Vec::new()),
        mask(side + 1, 1, vec![0; side as usize + 1]),
        mask(1, side + 1, vec![0; side as usize + 1]),
        mask(2, 2, vec![0; 3]),
        patch(2, 7),
        patch(side + 1, 4 * (side as usize + 1)),
        no_source,
    ] {
        let result = store.put(&blob);
        assert!(matches!(result, Err(PutError::Invalid)), "{:?}: {result:?}", blob.shape);
    }
    for (size, length) in [
        (shape(0, 1), 1),
        (shape(1, 1), MAX_BASE_BYTES - 31),
        (shape(1, 1), u64::MAX),
    ] {
        let result = store.put_base(size, length, &mut Broken);
        assert!(matches!(result, Err(PutError::Invalid)), "{result:?}");
    }
    assert_eq!(disk.count(FsOp::CreateDirectory), 0);
    assert_eq!(disk.count(FsOp::OpenAppend), 0);
}

#[test]
fn a_source_of_another_length_or_one_that_fails_leaves_no_file() {
    let root = TempRoot::new("blob-source");
    let store = real(&root);

    let result = store.put_base(shape(1, 1), 4, &mut &b"abc"[..]);
    assert!(
        matches!(&result, Err(PutError::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof),
        "{result:?}"
    );
    let result = store.put_base(shape(1, 1), 2, &mut &b"abc"[..]);
    assert!(matches!(result, Err(PutError::Invalid)), "{result:?}");
    let result = store.put_base(shape(1, 1), 4, &mut (&b"abc"[..]).chain(Broken));
    assert!(
        matches!(&result, Err(PutError::Io(error)) if error.kind() == io::ErrorKind::BrokenPipe),
        "{result:?}"
    );

    assert_eq!(file_count(&root), 0);
}

#[test]
fn a_missing_file_and_one_that_cannot_be_opened_are_told_apart() {
    let (disk, store) = fake();
    let key = key_of(&small_mask_file());
    assert!(matches!(store.get(key), Err(GetError::Missing)));
    assert!(matches!(store.get_base(key, &mut Vec::new()), Err(GetError::Missing)));
    store.put(&small_mask()).expect("put");
    disk.fail(FsOp::OpenRead, store.path(key), io::ErrorKind::PermissionDenied);
    let result = store.get(key);
    assert!(matches!(result, Err(GetError::Io(_))), "{result:?}");
}

#[test]
fn restore_writes_a_file_that_is_gone_and_refuses_other_content() {
    let (disk, store) = fake();
    let key = store.put(&small_mask()).expect("put");
    let base = store.put_base(shape(1, 1), 3, &mut &b"abc"[..]).expect("base");
    disk.delete(&store.path(key)).expect("delete");
    disk.delete(&store.path(base)).expect("delete");

    store.restore(key, &small_mask()).expect("restore");
    store
        .restore_base(base, shape(1, 1), 3, &mut &b"abc"[..])
        .expect("restore");
    assert_eq!(store.get(key).expect("get"), small_mask());
    store.get_base(base, &mut Vec::new()).expect("get");
    // The file is there: nothing is read from the source.
    store.restore_base(base, shape(1, 1), 3, &mut Broken).expect("kept");

    disk.delete(&store.path(key)).expect("delete");
    assert!(store.restore(key, &mask(1, 1, vec![1])).is_err());
    assert!(matches!(store.get(key), Err(GetError::Missing)));
}

#[test]
fn every_failing_step_leaves_the_store_intact() {
    let other = mask(1, 1, vec![42]);
    let key = key_of(&small_mask_file());
    for damaged in [false, true] {
        let setup = || {
            let disk = Arc::new(FakeFileSystem::new());
            let faults = Arc::new(FaultInjectionFileSystem::new(Arc::clone(&disk)));
            let store = BlobStore::new(Arc::clone(&faults) as _, folder());
            let other_key = store.put(&other).expect("other");
            if damaged {
                disk.add_file(store.path(key), b"cut");
            }
            faults.arm(None);
            (disk, faults, store, other_key)
        };
        let (_, faults, store, _) = setup();
        store.put(&small_mask()).expect("put");
        let steps = faults.kinds();
        let expected: &[&str] = if damaged {
            &["mkdir", "append", "delete", "rename"]
        } else {
            &["mkdir", "append", "rename"]
        };
        assert_eq!(steps, expected);

        for (index, step) in steps.iter().enumerate() {
            for kind in FaultKind::ALL.into_iter().filter(|kind| kind.applies(step)) {
                let at = format!("damaged {damaged}, {kind:?} at {step}");
                let (disk, faults, store, other_key) = setup();
                faults.arm(Some(FaultPlan { at: index + 1, kind }));
                let result = store.put(&small_mask());
                let died = faults.dead();
                faults.arm(None);

                match store.get(key) {
                    Ok(blob) => assert_eq!(blob, small_mask(), "{at}"),
                    Err(GetError::Missing) => assert!(result.is_err(), "{at}"),
                    // The damaged file that was there before, not yet replaced.
                    Err(GetError::Damaged) => assert!(damaged && result.is_err(), "{at}"),
                    Err(error) => panic!("{at}: {error}"),
                }
                assert_eq!(store.get(other_key).expect("other"), other, "{at}");
                if !died {
                    let leftover = disk
                        .all_files()
                        .into_iter()
                        .any(|path| path.extension().is_some_and(|extension| extension == "tmp"));
                    assert!(!leftover, "{at}");
                }
                assert_eq!(store.put(&small_mask()).expect("put again"), key, "{at}");
                assert_eq!(store.get(key).expect("get"), small_mask(), "{at}");
            }
        }
    }
}
