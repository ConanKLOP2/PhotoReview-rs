//! `score`: compares result pictures (8-bit binary PGM masks or PPM images) with a reference, and writes a side-by-side
//! PNG for judging without knowing which result is which.

use std::path::Path;

use pr_core::session::store::sha256;
use serde_json::{Value, json};

use crate::{Args, EXIT_OUTPUT, EXIT_SCORE, Failure};

const MAX_SIDE: usize = 16_384;
const GAP: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    width: usize,
    height: usize,
    /// 1 (grey) or 3 (RGB).
    channels: usize,
    data: Vec<u8>,
}

fn token<'a>(rest: &mut &'a [u8]) -> Option<&'a str> {
    loop {
        *rest = rest.trim_ascii_start();
        if rest.first() != Some(&b'#') {
            break;
        }
        let end = rest.iter().position(|&b| b == b'\n')?;
        *rest = &rest[end..];
    }
    let end = rest.iter().position(u8::is_ascii_whitespace)?;
    let (head, tail) = rest.split_at(end);
    *rest = tail;
    std::str::from_utf8(head).ok()
}

fn parse_pnm(bytes: &[u8]) -> Option<Picture> {
    let mut rest = bytes;
    let channels = match token(&mut rest)? {
        "P5" => 1,
        "P6" => 3,
        _ => return None,
    };
    let mut side = || {
        token(&mut rest)?
            .parse::<usize>()
            .ok()
            .filter(|&s| s > 0 && s <= MAX_SIDE)
    };
    let (width, height) = (side()?, side()?);
    if token(&mut rest)? != "255" {
        return None;
    }
    // Exactly one whitespace byte separates the header from the pixels.
    let data = rest.get(1..)?;
    (data.len() == width * height * channels).then(|| Picture {
        width,
        height,
        channels,
        data: data.to_vec(),
    })
}

/// (intersection over union, false area, missed area) of two masks thresholded at half; the areas are shares of the
/// picture.
fn mask_scores(reference: &[u8], candidate: &[u8]) -> (f64, f64, f64) {
    let (mut both, mut extra, mut missed) = (0u64, 0u64, 0u64);
    for (&r, &c) in reference.iter().zip(candidate) {
        match (r >= 128, c >= 128) {
            (true, true) => both += 1,
            (false, true) => extra += 1,
            (true, false) => missed += 1,
            (false, false) => {}
        }
    }
    let union = both + extra + missed;
    let iou = if union == 0 { 1.0 } else { both as f64 / union as f64 };
    let total = reference.len().max(1) as f64;
    (iou, extra as f64 / total, missed as f64 / total)
}

/// Peak signal-to-noise ratio in dB; `None` for identical pictures.
fn psnr(reference: &[u8], candidate: &[u8]) -> Option<f64> {
    let squares: u64 = reference
        .iter()
        .zip(candidate)
        .map(|(&r, &c)| u64::from(r.abs_diff(c)).pow(2))
        .sum();
    (squares > 0).then(|| 10.0 * (255.0 * 255.0 * reference.len() as f64 / squares as f64).log10())
}

/// Both pictures in RGB with a white gap; they have the same size.
fn side_by_side(left: &Picture, right: &Picture) -> Picture {
    let width = left.width * 2 + GAP;
    let mut data = Vec::with_capacity(width * left.height * 3);
    for y in 0..left.height {
        for (index, picture) in [left, right].into_iter().enumerate() {
            if index == 1 {
                data.resize(data.len() + GAP * 3, 255);
            }
            let row = picture.width * picture.channels;
            for pixel in picture.data[y * row..(y + 1) * row].chunks_exact(picture.channels) {
                match *pixel {
                    [grey] => data.extend_from_slice(&[grey; 3]),
                    _ => data.extend_from_slice(pixel),
                }
            }
        }
    }
    Picture {
        width,
        height: left.height,
        channels: 3,
        data,
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |c, _| {
            (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg())
        })
    })
}

fn adler32(bytes: &[u8]) -> u32 {
    let (a, b) = bytes.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65_521;
        (a, (b + a) % 65_521)
    });
    (b << 16) | a
}

fn chunk(png: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    // A picture is at most two sides of MAX_SIDE, and IDAT is split below, so the length fits.
    png.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = png.len();
    png.extend_from_slice(kind);
    png.extend_from_slice(body);
    let crc = crc32(&png[start..]);
    png.extend_from_slice(&crc.to_be_bytes());
}

/// An uncompressed (stored deflate) 8-bit RGB PNG.
fn png(picture: &Picture) -> Vec<u8> {
    let mut raw = Vec::new();
    for row in picture.data.chunks_exact(picture.width * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks = raw.chunks(usize::from(u16::MAX));
    let last = blocks.len().saturating_sub(1);
    for (index, block) in blocks.enumerate() {
        zlib.push(u8::from(index == last));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(picture.width as u32).to_be_bytes());
    header.extend_from_slice(&(picture.height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut out, b"IHDR", &header);
    for part in zlib.chunks(1 << 30) {
        chunk(&mut out, b"IDAT", part);
    }
    chunk(&mut out, b"IEND", &[]);
    out
}

fn load(path: &str) -> Result<(Picture, [u8; 32]), Failure> {
    let bytes = std::fs::read(Path::new(path)).map_err(|e| Failure::new(EXIT_SCORE, format!("{path}: {e}")))?;
    let picture =
        parse_pnm(&bytes).ok_or_else(|| Failure::new(EXIT_SCORE, format!("{path}: not an 8-bit binary PGM or PPM")))?;
    Ok((picture, sha256(&bytes)))
}

fn scores(reference: &Picture, candidate: &Picture, path: &str) -> Result<Value, Failure> {
    if (candidate.width, candidate.height, candidate.channels)
        != (reference.width, reference.height, reference.channels)
    {
        return Err(Failure::new(
            EXIT_SCORE,
            format!("{path}: another size or kind than the reference"),
        ));
    }
    let mut result = json!({ "file": path, "psnr_db": psnr(&reference.data, &candidate.data) });
    if reference.channels == 1 {
        let (iou, false_area, missed_area) = mask_scores(&reference.data, &candidate.data);
        result["iou"] = json!(iou);
        result["false_area"] = json!(false_area);
        result["missed_area"] = json!(missed_area);
    }
    Ok(result)
}

pub(crate) fn run(args: &Args) -> Result<(), Failure> {
    let out = args.require("out")?;
    let (reference_path, a_path) = (args.require("reference")?, args.require("a")?);
    let (reference, _) = load(reference_path)?;
    let (a, a_digest) = load(a_path)?;
    let b = args
        .get("b")
        .map(|path| load(path).map(|loaded| (path, loaded)))
        .transpose()?;

    let mut candidates = vec![scores(&reference, &a, a_path)?];
    if let Some((path, (picture, _))) = &b {
        candidates.push(scores(&reference, picture, path)?);
    }
    let mut report = json!({ "candidates": candidates });

    if let Some(png_path) = args.get("png") {
        let (left, right) = match &b {
            None => ((&reference, reference_path), (&a, a_path)),
            Some((path, (picture, digest))) => {
                // The side follows from the contents, so a judge cannot guess it from the order of the arguments.
                if sha256(&[a_digest, *digest].concat())[0] & 1 == 0 {
                    ((&a, a_path), (picture, *path))
                } else {
                    ((picture, *path), (&a, a_path))
                }
            }
        };
        std::fs::write(png_path, png(&side_by_side(left.0, right.0)))
            .map_err(|e| Failure::new(EXIT_OUTPUT, format!("{png_path}: {e}")))?;
        report["left"] = json!(left.1);
        report["right"] = json!(right.1);
    }
    std::fs::write(out, format!("{report:#}\n")).map_err(|e| Failure::new(EXIT_OUTPUT, format!("{out}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::{GAP, Picture, adler32, crc32, mask_scores, parse_pnm, png, psnr, side_by_side};

    #[test]
    fn pnm_needs_the_announced_pixels() {
        let grey = Picture {
            width: 2,
            height: 1,
            channels: 1,
            data: vec![10, 32],
        };
        assert_eq!(parse_pnm(b"P5\n# note\n2 1\n255\n\x0a\x20"), Some(grey));
        for bad in [
            &b"P5 2 1 255 \x0a"[..],
            b"P2 1 1 255 0",
            b"P5 2 1 65535 \x0a\x20",
            b"P5 99999 1 255 \x00",
        ] {
            assert_eq!(parse_pnm(bad), None);
        }
    }

    #[test]
    fn mask_scores_count_the_areas() {
        let (iou, false_area, missed_area) = mask_scores(&[255, 255, 0, 0], &[255, 0, 255, 0]);
        assert!((iou - 1.0 / 3.0).abs() < 1e-12);
        assert_eq!((false_area, missed_area), (0.25, 0.25));
        assert_eq!(mask_scores(&[0, 0], &[0, 0]), (1.0, 0.0, 0.0));
    }

    #[test]
    fn psnr_of_an_error_of_one_grey_level() {
        assert_eq!(psnr(&[7, 8], &[7, 8]), None);
        let db = psnr(&[0, 100], &[1, 99]).unwrap();
        assert!((db - 48.130_803_608_679_1).abs() < 1e-9, "{db}");
    }

    #[test]
    fn checksums_match_known_values() {
        assert_eq!(crc32(b"IEND"), 0xAE42_6082);
        assert_eq!(adler32(b"Wikipedia"), 0x11E6_0398);
    }

    #[test]
    fn the_png_holds_both_pictures_side_by_side() {
        let left = Picture {
            width: 1,
            height: 1,
            channels: 1,
            data: vec![9],
        };
        let right = Picture {
            width: 1,
            height: 1,
            channels: 3,
            data: vec![1, 2, 3],
        };
        let both = side_by_side(&left, &right);
        assert_eq!((both.width, both.height), (2 + GAP, 1));
        assert_eq!(both.data[..3], [9, 9, 9]);
        assert_eq!(both.data[both.data.len() - 3..], [1, 2, 3]);
        let bytes = png(&both);
        // Signature 8, IHDR 25, then IDAT: length, type, zlib header 2, block header 5, filter byte, pixels.
        assert_eq!(&bytes[37..41], b"IDAT");
        let pixels = 41 + 2 + 5 + 1;
        assert_eq!(bytes[pixels..pixels + both.data.len()], both.data[..]);
        assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND");
    }
}
