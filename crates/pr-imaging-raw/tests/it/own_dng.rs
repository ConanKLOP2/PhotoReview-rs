//! Rust-only: our own DNG reader on the golden file of the app's DNG writer (`pr-platform-win`, `export_dng.rs`).

use pr_core::sync::CancelToken;
use pr_imaging_raw::readers::dng::DngContainerReader;
use pr_imaging_raw::{InMemoryRawHeaderSource, RawContainerReader, RawFormat};

const GOLDEN: &[u8] = include_bytes!("../../../pr-platform-win/tests/fixtures/dng/linear-u16-8x6.dng");

#[test]
fn the_apps_dng_gives_its_preview_size_and_orientation() {
    let reader = DngContainerReader::new();
    assert!(reader.can_read(&GOLDEN[..64], ".dng"));

    let info = reader
        .read(&mut InMemoryRawHeaderSource::new(GOLDEN.to_vec()), &CancelToken::new())
        .expect("readable");

    assert_eq!(info.format, RawFormat::Dng);
    // The default crop of an 8 x 6 picture.
    assert_eq!((info.sensor_width, info.sensor_height), (6, 4));
    assert_eq!(info.orientation, 6);
    assert_eq!(info.previews.len(), 1, "{:?}", info.previews);
    let preview = &info.previews[0];
    assert_eq!((preview.offset, preview.length), (736, 23));
    assert_eq!((preview.width, preview.height), (8, 6));
}
