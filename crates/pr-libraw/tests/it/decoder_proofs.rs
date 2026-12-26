//! Equivalence proofs and killers for `pr_libraw::decoder`, found by mutation testing. The end-finder tests compare
//! `find_end_of_image` with an independent port of the documented contract; the last three enumerate the complete state that
//! reaches one mutated comparison (`decoder.rs` 727:15, 763:18, 771:14).
//! Hand-written, no golden file, no native DLL, no sleep on the passing path.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use pr_imaging::decode_types::DecodedImageOptions;
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_libraw::decoder::{SHARED_READ_CHUNK_BYTES, SharedReadError, find_end_of_image, read_file_shared};
use pr_test_support::TempRoot;

/// Pins that `DecodedImageOptions::default().orientation` is 1, so `LibRawDecoder::hand_off` writing `orientation: 1`
/// explicitly is equivalent to leaving the field at its default.
#[test]
fn default_decoded_image_options_orientation_is_one_so_hand_off_orientation_one_is_redundant() {
    assert_eq!(DecodedImageOptions::default().orientation, 1);
}

// ---------------------------------------------------------------------------------------------- pure JPEG end finder

/// Runs `work` on its own thread and fails the test if it has not finished within `seconds`. A mutant that turns one of the
/// scanning loops into an endless loop then FAILS fast (it is caught) instead of hanging the harness until its timeout.
fn bounded<T: Send + 'static>(seconds: u64, work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let _ = sender.send(work());
    });
    receiver
        .recv_timeout(Duration::from_secs(seconds))
        .unwrap_or_else(|_| panic!("did not finish within {seconds} s (an endless loop)"))
}

/// An independent port of the C# `FindEndOfImage` contract (structure walk, then the structure-free tail), written from the
/// documented rules rather than from the Rust body.
fn reference_end(b: &[u8]) -> Option<usize> {
    let len = b.len();
    if len < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut end = len;
    while end > 2 && (b[end - 1] == 0x00 || b[end - 1] == 0xFF) {
        end -= 1;
    }
    if end >= 4 && b[end - 1] == 0xD9 && b[end - 2] == 0xFF {
        return Some(end);
    }
    reference_structure(b).or_else(|| reference_tail(b))
}

fn reference_structure(b: &[u8]) -> Option<usize> {
    let len = b.len();
    let mut i = 2usize;
    loop {
        if i >= len || b[i] != 0xFF {
            return None;
        }
        while i < len && b[i] == 0xFF {
            i += 1;
        }
        let marker = *b.get(i)?;
        i += 1;
        match marker {
            0xD9 => return Some(i),
            0x00 | 0x01 | 0xD8 | 0xD0..=0xD7 => continue,
            _ => {}
        }
        let hi = *b.get(i)?;
        let lo = *b.get(i + 1)?;
        let segment = usize::from(hi) * 256 + usize::from(lo);
        if segment < 2 {
            return None;
        }
        i += segment;
        if i > len {
            return None;
        }
        if marker != 0xDA {
            continue;
        }
        loop {
            let byte = *b.get(i)?;
            if byte != 0xFF {
                i += 1;
                continue;
            }
            match *b.get(i + 1)? {
                0x00 | 0xD0..=0xD7 => i += 2,
                0xFF => i += 1,
                _ => break,
            }
        }
    }
}

fn reference_tail(b: &[u8]) -> Option<usize> {
    let len = b.len();
    if len < 2 {
        return None;
    }
    let lowest = len.saturating_sub(64 * 1024).max(2);
    let mut i = len - 2;
    loop {
        if i < lowest {
            return None;
        }
        if b[i] == 0xFF && b[i + 1] == 0xD9 {
            let structured = (i + 2..len - 1).any(|j| {
                b[j] == 0xFF && matches!(b[j + 1], 0xD8 | 0xDA | 0xDB | 0xDD | 0xFE | 0xC0..=0xCF | 0xE0..=0xEF)
            });
            return if structured { None } else { Some(i + 2) };
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}

fn agree(bytes: &[u8]) {
    let got = find_end_of_image(bytes).ok();
    let want = reference_end(bytes);
    assert_eq!(got, want, "{:02X?}", &bytes[..bytes.len().min(32)]);
}

/// Hand-made inputs that each exercise exactly one scanning loop, with the answer fixed by hand: 728 (strip of trailing 00/FF),
/// 750 (fill bytes), 783, 790, 791 (entropy data with a stuffed FF 00, a restart FF D0 and a doubled FF FF).
fn loop_cases() -> Vec<(&'static str, Vec<u8>, Option<usize>)> {
    vec![
        ("strip", vec![0xFF, 0xD8, 0xFF, 0xD9, 0x00, 0x00, 0x00], Some(4)),
        ("fill", vec![0xFF, 0xD8, 0xFF, 0xFF, 0xFF, 0xD9, 0x12], Some(6)),
        (
            "scan",
            vec![
                0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x03, 0x01, 0x11, 0xFF, 0x00, 0x22, 0xFF, 0xD0, 0x33, 0xFF, 0xFF, 0xFF,
                0xD9, 0x99,
            ],
            Some(18),
        ),
    ]
}

fn check_loop_cases() {
    for (name, bytes, expected) in loop_cases() {
        let got = bounded(10, {
            let bytes = bytes.clone();
            move || find_end_of_image(&bytes).ok()
        });
        assert_eq!(got, expected, "{name}");
        assert_eq!(reference_end(&bytes), expected, "reference {name}");
    }
}

/// `read_file_shared` loops: an empty file, tiny files and files around one chunk are read to the end without hanging.
#[test]
fn read_file_shared_terminates_for_empty_small_and_multi_chunk_files() {
    let memory: Arc<dyn MemoryInfoSource> = Arc::new(|| MemoryInfo {
        total_available: 64 << 30,
        load: 0,
    });
    let root = TempRoot::new("n4-read-shared");
    for size in [
        0usize,
        1,
        2,
        SHARED_READ_CHUNK_BYTES - 1,
        SHARED_READ_CHUNK_BYTES,
        SHARED_READ_CHUNK_BYTES + 1,
    ] {
        let path = root.join(format!("f{size}.raw"));
        let content: Vec<u8> = (0..size).map(|i| (i % 253) as u8).collect();
        std::fs::write(&path, &content).expect("fixture");
        let memory = Arc::clone(&memory);
        let read = bounded(20, move || {
            read_file_shared(&path, &pr_core::sync::CancelToken::none(), memory.as_ref())
        });
        match read {
            Ok(bytes) => assert_eq!(&*bytes, content.as_slice(), "size {size}"),
            Err(SharedReadError::Io(e)) => panic!("size {size}: {e}"),
            Err(other) => panic!("size {size}: {other:?}"),
        }
    }
}

/// A file cut short after its length was measured (here: by the memory probe, which runs between the length and the first
/// chunk) is an I/O error, whether the missing bytes are in the first chunk or a later one.
#[test]
fn read_file_shared_of_a_file_that_shrinks_is_an_error() {
    let root = TempRoot::new("n4-read-shrinks");
    for kept in [0, SHARED_READ_CHUNK_BYTES] {
        let path = root.join(format!("f{kept}.raw"));
        std::fs::write(&path, vec![7u8; SHARED_READ_CHUNK_BYTES + 10]).expect("fixture");
        let cut = path.clone();
        let probe: Arc<dyn MemoryInfoSource> = Arc::new(move || {
            std::fs::OpenOptions::new()
                .write(true)
                .open(&cut)
                .and_then(|file| file.set_len(kept as u64))
                .expect("shrink");
            MemoryInfo {
                total_available: 64 << 30,
                load: 0,
            }
        });
        let read = read_file_shared(&path, &pr_core::sync::CancelToken::none(), probe.as_ref());
        match read {
            Err(SharedReadError::Io(error)) => assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof, "{kept}"),
            other => panic!("kept {kept}: {:?}", other.map(|bytes| bytes.len())),
        }
    }
}

/// Differential test against the independent reference over exhaustive small domains: short tails, 00/FF tails, every 16-bit
/// segment length, every 6-byte marker/length triple and segments ending near the end of the data. Inputs shorter than 4 bytes
/// are refused before the tail scan.
#[test]
fn the_end_finder_agrees_with_the_reference_on_the_boundary_families() {
    // Hang guard first: an endless loop fails here after 10 s instead of hanging the big run below.
    check_loop_cases();
    bounded(60, || {
        for len in 0..=2usize {
            let total = 1u32 << (8 * len);
            for v in 0..total {
                let bytes: Vec<u8> = (0..len).map(|k| (v >> (8 * k)) as u8).collect();
                assert!(find_end_of_image(&bytes).is_err(), "{bytes:02X?}");
            }
        }
        for v in 0..(1u32 << 24) {
            let bytes = [v as u8, (v >> 8) as u8, (v >> 16) as u8];
            assert!(find_end_of_image(&bytes).is_err());
        }

        let alphabet = [0x00u8, 0x01, 0xD0, 0xD9, 0xDA, 0xFF, 0xC0, 0x12];
        for tail_len in 0..=6usize {
            let total = alphabet.len().pow(tail_len as u32);
            for n in 0..total {
                let mut bytes = vec![0xFF, 0xD8];
                let mut rest = n;
                for _ in 0..tail_len {
                    bytes.push(alphabet[rest % alphabet.len()]);
                    rest /= alphabet.len();
                }
                agree(&bytes);
            }
        }
        for tail_len in 0..=14usize {
            for n in 0..(1u32 << tail_len) {
                let mut bytes = vec![0xFF, 0xD8];
                bytes.extend((0..tail_len).map(|k| if (n >> k) & 1 == 1 { 0xFF } else { 0x00 }));
                agree(&bytes);
            }
        }
        for length in 0..=u16::MAX {
            let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xE0];
            bytes.extend_from_slice(&length.to_be_bytes());
            if length >= 2 {
                bytes.resize(4 + usize::from(length), 0x55);
            }
            bytes.extend_from_slice(&[0xFF, 0xD9, 0x12]);
            agree(&bytes);
        }
        for marker in 0..=u8::MAX {
            for length in 0..=u16::MAX {
                let l = length.to_be_bytes();
                agree(&[0xFF, 0xD8, 0xFF, marker, l[0], l[1]]);
            }
        }
        let lengths: Vec<usize> = (2..=600usize)
            .chain([1023, 1024, 1025, 4095, 4096, 65534, 65535])
            .collect();
        for marker in [0xE0u8, 0xDA, 0xC0, 0xFE] {
            for &length in &lengths {
                for body in [length.saturating_sub(3), length - 2, length - 1, length] {
                    let mut bytes = vec![0xFF, 0xD8, 0xFF, marker, (length >> 8) as u8, length as u8];
                    bytes.resize(6 + body, 0x55);
                    agree(&bytes);
                }
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------- whole-domain run proofs

/// Runs `body(first_marker..last_marker)` on four threads that split the 256 marker values.
fn split_markers(body: impl Fn(u8) + Sync) {
    let body = &body;
    thread::scope(|scope| {
        for quarter in 0..4u16 {
            scope.spawn(move || {
                for marker in (quarter * 64)..(quarter * 64 + 64) {
                    body(marker as u8);
                }
            });
        }
    });
}

// ------------------------------------------------------------------------------------------------ 727:15

/// decoder.rs:727:15 `while end > 2 && ...` -> `end >= 2 && ...`: differs only at `end == 2`, where `bytes[1]` is `D8` (the guard
/// runs first), not a padding byte. Runs all 256 values of it with every 00/FF tail of 2..=12 bytes; the result must be an error.
#[test]
fn the_strip_loop_stop_at_two_reads_only_a_byte_the_guard_already_fixed() {
    let mut inputs = 0usize;
    for second in 0..=255u8 {
        for tail_length in 2..=12usize {
            for pattern in 0u32..(1 << tail_length) {
                let mut bytes = vec![0xFF, second];
                bytes.extend((0..tail_length).map(|bit| if pattern >> bit & 1 == 1 { 0xFF } else { 0x00 }));
                agree(&bytes);
                assert!(
                    find_end_of_image(&bytes).is_err(),
                    "all padding has no EOI: {bytes:02X?}"
                );
                inputs += 1;
            }
        }
    }
    assert_eq!(inputs, 256 * 8188);
    // The premise, stated as a run: the only second byte that gets past the guard is D8, and D8 is not a padding byte.
    let accepted: Vec<u8> = (0..=255u8)
        .filter(|&second| {
            let probe = [0xFF, second, 0xFF, 0xD9];
            find_end_of_image(&probe).is_ok()
        })
        .collect();
    assert_eq!(accepted, vec![0xD8], "only FF D8 starts a stream");
    assert!(![0x00u8, 0xFF].contains(&0xD8));
}

// ------------------------------------------------------------------------------------------------ 763:18

/// decoder.rs:763:18 `if i + 2 > len` -> `>=`: differs only at `i + 2 == len` (just the two length bytes left), and every
/// continuation answers `None`. Runs the whole state (marker x high x low = 2^24) after four earlier-history shapes.
#[test]
fn every_marker_and_length_pair_left_exactly_at_the_end_is_decided_like_the_reference() {
    let histories: [&[u8]; 4] = [
        &[],
        &[0xFF, 0xE0, 0x00, 0x02],
        &[0xFF, 0xFF, 0xFF, 0xFE, 0x00, 0x04, 0x41, 0x42],
        &[0xFF, 0xFF, 0xE1, 0x00, 0x03, 0x99],
    ];
    for history in histories {
        split_markers(|marker| {
            let mut bytes = vec![0xFF, 0xD8];
            bytes.extend_from_slice(history);
            bytes.extend_from_slice(&[0xFF, marker, 0, 0]);
            let high = bytes.len() - 2;
            for hi in 0..=255u8 {
                for lo in 0..=255u8 {
                    bytes[high] = hi;
                    bytes[high + 1] = lo;
                    agree(&bytes);
                }
            }
        });
    }
}

// ------------------------------------------------------------------------------------------------ 771:14

/// decoder.rs:771:14 `if i > len` -> `==` / `>=`: all three agree for every `i >= len` because the next check answers `None`.
/// Runs every marker x segment length 2..=65535, with the file ending at the segment end and cut after the length bytes.
#[test]
fn every_segment_that_ends_at_or_past_the_end_of_the_file_is_decided_like_the_reference() {
    split_markers(|marker| {
        // `FF D8 FF <marker> hi lo`, then payload up to the largest segment. The payload ends in `FF D9 11` so that the structure-free
        // tail scan stops after two steps instead of walking 64 KiB for each of the 16 million files.
        let mut full = vec![0xFF, 0xD8, 0xFF, marker, 0, 0];
        full.resize(4 + 65_535, 0x11);
        for length in 2..=65_535usize {
            let end = 4 + length;
            full[4] = (length >> 8) as u8;
            full[5] = (length & 0xFF) as u8;
            // i == len: the segment ends exactly at the end of the file.
            let tail = end - 3;
            let saved = [full[tail], full[tail + 1]];
            if length >= 5 {
                full[tail] = 0xFF;
                full[tail + 1] = 0xD9;
            }
            agree(&full[..end]);
            full[tail] = saved[0];
            full[tail + 1] = saved[1];
            // i > len: only the two length bytes are present.
            agree(&full[..6]);
        }
    });
}
