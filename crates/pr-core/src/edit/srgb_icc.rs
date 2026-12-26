//! Rust-only: the sRGB ICC profile an exported file carries, built in code (ICC.1 version 2.1, big-endian). Pure.

/// Entries of the tone curve.
const CURVE_POINTS: u32 = 1024;
const HEADER_BYTES: usize = 128;
/// D50, the illuminant of the profile connection space.
const D50: [f64; 3] = [0.9642, 1.0, 0.8249];

/// `value` as a big-endian s15Fixed16Number.
fn s15(value: f64) -> [u8; 4] {
    // The values are constants far inside the range.
    ((value * 65536.0).round() as i32).to_be_bytes()
}

/// A tag type signature and its reserved word.
fn typed(signature: &[u8; 4]) -> Vec<u8> {
    let mut data = signature.to_vec();
    data.extend_from_slice(&[0; 4]);
    data
}

fn xyz(values: [f64; 3]) -> Vec<u8> {
    let mut data = typed(b"XYZ ");
    values.into_iter().for_each(|value| data.extend_from_slice(&s15(value)));
    data
}

/// `textDescriptionType` with the ASCII text only.
fn description(text: &str) -> Vec<u8> {
    let mut data = typed(b"desc");
    data.extend_from_slice(&(text.len() as u32 + 1).to_be_bytes());
    data.extend_from_slice(text.as_bytes());
    data.push(0);
    // No Unicode text (language code, count) and no ScriptCode text (code, count, 67 bytes).
    data.extend_from_slice(&[0; 4 + 4 + 2 + 1 + 67]);
    data
}

fn text(value: &str) -> Vec<u8> {
    let mut data = typed(b"text");
    data.extend_from_slice(value.as_bytes());
    data.push(0);
    data
}

/// The decoding curve of IEC 61966-2-1: stored level to linear light.
fn curve() -> Vec<u8> {
    let mut data = typed(b"curv");
    data.extend_from_slice(&CURVE_POINTS.to_be_bytes());
    for index in 0..CURVE_POINTS {
        let stored = f64::from(index) / f64::from(CURVE_POINTS - 1);
        let linear = if stored <= 0.040_45 {
            stored / 12.92
        } else {
            ((stored + 0.055) / 1.055).powf(2.4)
        };
        data.extend_from_slice(&((linear * 65535.0).round() as u16).to_be_bytes());
    }
    data
}

/// The bytes of the profile.
#[must_use]
pub fn srgb_icc() -> Vec<u8> {
    // Each element with the signatures of the tags that point at it.
    let elements: [(&[&[u8; 4]], Vec<u8>); 7] = [
        (&[b"desc"], description("sRGB")),
        (&[b"cprt"], text("No copyright")),
        (&[b"wtpt"], xyz(D50)),
        (&[b"rXYZ"], xyz([0.4361, 0.2225, 0.0139])),
        (&[b"gXYZ"], xyz([0.3851, 0.7169, 0.0971])),
        (&[b"bXYZ"], xyz([0.1431, 0.0606, 0.7141])),
        (&[b"rTRC", b"gTRC", b"bTRC"], curve()),
    ];
    let tags: usize = elements.iter().map(|(signatures, _)| signatures.len()).sum();
    let data_start = HEADER_BYTES + 4 + tags * 12;
    let mut table = (tags as u32).to_be_bytes().to_vec();
    let mut data = Vec::new();
    for (signatures, element) in &elements {
        let offset = (data_start + data.len()) as u32;
        for signature in *signatures {
            table.extend_from_slice(*signature);
            table.extend_from_slice(&offset.to_be_bytes());
            table.extend_from_slice(&(element.len() as u32).to_be_bytes());
        }
        data.extend_from_slice(element);
        data.resize(data.len().next_multiple_of(4), 0);
    }

    let mut profile = vec![0; HEADER_BYTES];
    let size = (data_start + data.len()) as u32;
    profile[0..4].copy_from_slice(&size.to_be_bytes());
    profile[8..12].copy_from_slice(&0x0210_0000_u32.to_be_bytes());
    profile[12..16].copy_from_slice(b"mntr");
    profile[16..20].copy_from_slice(b"RGB ");
    profile[20..24].copy_from_slice(b"XYZ ");
    // Creation date, fixed so that every export is the same: 2026-01-01.
    profile[24..30].copy_from_slice(&[0x07, 0xEA, 0, 1, 0, 1]);
    profile[36..40].copy_from_slice(b"acsp");
    for (index, value) in D50.into_iter().enumerate() {
        profile[68 + index * 4..72 + index * 4].copy_from_slice(&s15(value));
    }
    profile.extend_from_slice(&table);
    profile.extend_from_slice(&data);
    profile
}
