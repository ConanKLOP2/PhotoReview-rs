//! Rust-only measurement of the bytes read for the header of one photo (LI8). No C# twin. It is not part of
//! `library_measure.rs`: its codecs and padding buffers would raise the peak working set printed there.
//!
//! `cargo test --release --locked -p pr-shell --test library_measure_header -- --ignored --nocapture`

#![cfg(windows)]

use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pr_core::abstractions::{PhysicalSourceReader, ReadSeek, SourceReadPriority, SourceReader};
use pr_imaging::metadata_reader::ExifReader;
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging_raw::decoder::{RawDecoder, RawDecoderOptions};
use pr_platform_win::physical_memory::WindowsPhysicalMemory;
use pr_platform_win::wic::decoder::WicDirectDecoder;
use pr_test_support::TempRoot;
use pr_test_support::raw::{build_tiff, camera_exif_tiff, create_minimal_jpeg, jpeg_with_exif};

/// Counts the bytes that are taken from the source streams.
struct Counting(Arc<AtomicU64>);

struct Counted {
    inner: Box<dyn ReadSeek>,
    bytes: Arc<AtomicU64>,
}

impl Read for Counted {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        self.bytes.fetch_add(count as u64, Ordering::SeqCst);
        Ok(count)
    }
}

impl Seek for Counted {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

impl SourceReader for Counting {
    fn open_source(
        &self,
        path: &Path,
        priority: SourceReadPriority,
        buffer_size: usize,
    ) -> io::Result<Box<dyn ReadSeek>> {
        let inner = PhysicalSourceReader.open_source(path, priority, buffer_size)?;
        Ok(Box::new(Counted {
            inner,
            bytes: Arc::clone(&self.0),
        }))
    }
}

/// `data` followed by 8 MiB of zeros, so that a header read is told from a read of the whole file.
fn padded(temp: &TempRoot, name: &str, data: &[u8]) -> PathBuf {
    let path = temp.join(name);
    let mut file = std::fs::File::create(&path).expect("create");
    file.write_all(data).expect("write");
    file.write_all(&vec![0_u8; 8 << 20]).expect("pad");
    path
}

fn report(kind: &str, reader: &dyn ExifReader, bytes: &AtomicU64, path: &Path) {
    bytes.store(0, Ordering::SeqCst);
    let found = reader.read_exif(&path.to_string_lossy(), SourceReadPriority::Preload);
    let length = std::fs::metadata(path).expect("stat").len();
    println!(
        "header of one synthetic {kind}: {} bytes of {length}, result {found:?}",
        bytes.load(Ordering::SeqCst)
    );
}

#[test]
#[ignore = "manual: measurement, needs the Windows imaging codecs"]
fn bytes_read_for_one_header() {
    let temp = TempRoot::new("library-measure-header");
    let bytes = Arc::new(AtomicU64::new(0));
    let source: Arc<dyn SourceReader> = Arc::new(Counting(Arc::clone(&bytes)));
    let wic = Arc::new(WicDirectDecoder::new(
        PixelBufferImageCodec::shared(),
        Some(Arc::clone(&source)),
        Arc::new(WindowsPhysicalMemory),
    ));
    let raw = RawDecoder::with_options(
        wic.clone(),
        RawDecoderOptions {
            source_reader: Some(source),
            ..RawDecoderOptions::default()
        },
    );

    let preview = jpeg_with_exif(&create_minimal_jpeg(640, 480), &camera_exif_tiff());
    let nef = padded(&temp, "synthetic.nef", &build_tiff(true, Some(&preview), 1, 42));
    report("RAW", &raw, &bytes, &nef);

    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/wic-direct/tiff-make-32x24.tif");
    let tiff = padded(&temp, "synthetic.tif", &std::fs::read(fixture).expect("fixture"));
    report("TIFF", wic.as_ref(), &bytes, &tiff);

    println!("header of one HEIC: not measured, the tests have no HEIC file");
}
