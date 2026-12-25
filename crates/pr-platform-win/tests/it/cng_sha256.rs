//! `pr_platform_win::cng_sha256`: NIST SHA-256 vectors (FIPS 180 examples and a CAVP short message) one-shot and in
//! several update splits, a differential run against `pr_core`'s portable SHA-256, and the `FileHashService` wiring.
//! `measure_sha256_throughput` (ignored) prints MB/s.

#![cfg(windows)]

use std::io::Cursor;
use std::sync::Arc;

use pr_app::misc::file_hash::{FileHashService, FileHasher, PortableSha256Provider, Sha256Provider};
use pr_core::edit::store::{identify, identify_with};
use pr_core::sync::CancelToken;
use pr_platform_win::cng_sha256::CngSha256Provider;
use pr_test_support::TempRoot;

fn digest(provider: &dyn Sha256Provider, parts: &[&[u8]]) -> [u8; 32] {
    let mut stream = provider.start().unwrap();
    for part in parts {
        stream.update(part).unwrap();
    }
    stream.finish().unwrap()
}

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn nist_vectors() -> Vec<(Vec<u8>, &'static str)> {
    vec![
        (
            Vec::new(),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        ),
        (
            vec![0xd3],
            "28969cdfa74a12c82f3bad960b0b000aca2ac329deea5c2328ebc6f2ba9802c1",
        ),
        (
            b"abc".to_vec(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        ),
        (
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq".to_vec(),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1",
        ),
        (
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu"
                .to_vec(),
            "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1",
        ),
        (
            vec![b'a'; 1_000_000],
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0",
        ),
    ]
}

#[test]
fn nist_vectors_match_for_both_providers_in_every_update_split() {
    let providers: [&dyn Sha256Provider; 2] = [&CngSha256Provider, &PortableSha256Provider];
    for provider in providers {
        for (message, expected) in nist_vectors() {
            let len = message.len();
            assert_eq!(hex(digest(provider, &[&message])), expected, "one-shot, {len} bytes");
            for chunk in [1usize, 7, 55, 63, 64, 65, 1000, 1 << 20] {
                let parts: Vec<&[u8]> = message.chunks(chunk).collect();
                assert_eq!(hex(digest(provider, &parts)), expected, "{len} bytes in {chunk}");
            }
            let (head, tail) = message.split_at(len / 3);
            assert_eq!(
                hex(digest(provider, &[head, &[], tail, &[]])),
                expected,
                "empty updates"
            );
        }
    }
}

#[test]
fn cng_matches_the_portable_sha256_around_the_block_boundaries() {
    let data: Vec<u8> = (0..(1usize << 20) + 1).map(|i| (i * 31 % 251) as u8).collect();
    for len in (0..=200).chain([4095, 4096, 4097, (1 << 20) - 1, 1 << 20, (1 << 20) + 1]) {
        let message = &data[..len];
        let expected = pr_core::session::store::sha256(message);
        assert_eq!(digest(&CngSha256Provider, &[message]), expected, "len {len}");
        let (head, tail) = message.split_at(len / 2);
        assert_eq!(digest(&CngSha256Provider, &[head, tail]), expected, "len {len} split");
    }
}

#[test]
fn file_hash_service_with_cng_returns_the_upper_hex_digest_of_a_multi_chunk_file() {
    let root = TempRoot::new("cng-sha256");
    let path = root.join("large.bin");
    let content: Vec<u8> = (0..3 * (1usize << 20) + 17).map(|i| (i % 253) as u8).collect();
    std::fs::write(&path, &content).unwrap();
    let expected: String = pr_core::session::store::sha256(&content)
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect();
    let service = FileHashService::new(None)
        .unwrap()
        .with_sha256(Arc::new(CngSha256Provider));
    assert_eq!(service.get(&path, &CancelToken::new()).unwrap(), expected);
}

#[test]
fn the_edit_fingerprint_with_cng_is_the_portable_one() {
    let picture: Vec<u8> = (0..300 * 1024u32).map(|i| (i % 251) as u8).collect();
    let tiff = [b"II*\0".as_slice(), &picture].concat();
    // SOI and a DQT segment of 65 bytes: the image data starts at the marker.
    let jpeg = [[0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x43].as_slice(), &[0; 65], &picture].concat();
    for file in [tiff, jpeg] {
        let identity = identify_with(&mut Cursor::new(&file), &CngSha256Provider).unwrap();
        assert_eq!(identity, identify(&mut Cursor::new(&file)).unwrap());
    }
}

#[test]
#[ignore = "slow: throughput measurement, run in release with --nocapture"]
fn measure_sha256_throughput() {
    let data: Vec<u8> = (0..64usize << 20).map(|i| (i * 31 % 251) as u8).collect();
    let parts: Vec<&[u8]> = data.chunks(1 << 20).collect();
    let providers: [(&str, &dyn Sha256Provider); 2] =
        [("portable", &PortableSha256Provider), ("cng", &CngSha256Provider)];
    for round in 0..3 {
        for (name, provider) in providers {
            let start = std::time::Instant::now();
            std::hint::black_box(digest(provider, std::hint::black_box(&parts)));
            let seconds = start.elapsed().as_secs_f64();
            println!("round {round}: {name} {:.0} MB/s", data.len() as f64 / 1e6 / seconds);
        }
    }
}
