//! Fallback-chain integration goldens. Each case uses fake decoders, source reads, and container metadata so
//! the production fallback decisions are exercised without native codecs or access to a user's files.

use std::fs::{self, OpenOptions};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use pr_core::abstractions::{ReadSeek, SourceReadPriority, SourceReader};
use pr_core::sync::CancelToken;
use pr_imaging::cache::source_bytes::SourceBytesCache;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest, DecodedImageView, ImageInfo, PlatformImage};
use pr_imaging::decoder_traits::{CancellableImageDecoder, DecodeError, ImageDecoder};
use pr_imaging_raw::decoder::{RawDecoder, RawDecoderOptions};
use pr_imaging_raw::registry::RawContainerReaderRegistry;
use pr_imaging_raw::routing::{FormatRoutingDecoder, RawRoutingTexts};
use pr_imaging_raw::{
    EmbeddedPreview, EmbeddedPreviewKind, ExifBlock, PreviewColorSpace, RawContainerInfo, RawContainerReader,
    RawFormat, RawHeaderError, RawHeaderSource, RawPreviewFallback,
};
use pr_test_support::TempRoot;
use pr_test_support::golden;
use serde_json::{Value, json};

#[derive(Default)]
struct IoStats {
    opens: AtomicUsize,
    bytes: AtomicUsize,
    container_reads: AtomicUsize,
}

struct MemoryReader {
    bytes: Arc<[u8]>,
    stats: Arc<IoStats>,
}

impl SourceReader for MemoryReader {
    fn open_source(&self, _: &Path, _: SourceReadPriority, _: usize) -> io::Result<Box<dyn ReadSeek>> {
        self.stats.opens.fetch_add(1, Ordering::SeqCst);
        Ok(Box::new(CountingCursor {
            cursor: Cursor::new(Arc::clone(&self.bytes)),
            stats: Arc::clone(&self.stats),
        }))
    }
}

struct CountingCursor {
    cursor: Cursor<Arc<[u8]>>,
    stats: Arc<IoStats>,
}

impl Read for CountingCursor {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.cursor.read(output)?;
        self.stats.bytes.fetch_add(count, Ordering::SeqCst);
        Ok(count)
    }
}

impl Seek for CountingCursor {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

struct FixedReader {
    info: Option<RawContainerInfo>,
    stats: Arc<IoStats>,
}

impl RawContainerReader for FixedReader {
    fn can_read(&self, _: &[u8], extension: &str) -> bool {
        self.info.is_some() && !extension.is_empty()
    }

    fn read(&self, _: &mut dyn RawHeaderSource, _: &CancelToken) -> Result<RawContainerInfo, RawHeaderError> {
        self.stats.container_reads.fetch_add(1, Ordering::SeqCst);
        self.info
            .clone()
            .ok_or_else(|| RawHeaderError::invalid_data("no RAW reader"))
    }
}

struct FakeImage {
    width: i32,
    height: i32,
    original_width: i32,
    original_height: i32,
}

impl DecodedImageView for FakeImage {
    fn pixel_width(&self) -> i32 {
        self.width
    }
    fn pixel_height(&self) -> i32 {
        self.height
    }
    fn downscaled(&self) -> bool {
        false
    }
    fn orientation(&self) -> i32 {
        1
    }
    fn original_width(&self) -> i32 {
        self.original_width
    }
    fn original_height(&self) -> i32 {
        self.original_height
    }
    fn estimated_bytes(&self) -> i64 {
        i64::from(self.width) * i64::from(self.height) * 4
    }
    fn platform_image(&self) -> &PlatformImage {
        unreachable!("golden tests only inspect metadata")
    }
}

#[derive(Default)]
struct DecoderStats {
    preview_lengths: Mutex<Vec<usize>>,
    preview_requests: Mutex<Vec<Value>>,
    full_calls: AtomicUsize,
}

struct FakeDecoder {
    spec: Value,
    stats: Arc<DecoderStats>,
    full: bool,
    physical_path: Option<PathBuf>,
}

impl FakeDecoder {
    fn result(&self, value: &Value) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if let Some(error) = value.get("throw") {
            return Err(make_error(error));
        }
        let dimensions = value.get("ok").unwrap_or(value);
        let width = dimensions["w"].as_i64().unwrap_or(1) as i32;
        let height = dimensions["h"].as_i64().unwrap_or(1) as i32;
        let original_width = dimensions["original"][0].as_i64().unwrap_or(width as i64) as i32;
        let original_height = dimensions["original"][1].as_i64().unwrap_or(height as i64) as i32;
        Ok(Arc::new(FakeImage {
            width,
            height,
            original_width,
            original_height,
        }))
    }
}

impl ImageDecoder for FakeDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if self.full {
            self.stats.full_calls.fetch_add(1, Ordering::SeqCst);
            return self.result(&self.spec);
        }
        let length = request.bytes.as_ref().map_or(0, |bytes| bytes.len());
        self.stats.preview_lengths.lock().unwrap().push(length);
        let (first_byte, last_byte) = request.bytes.as_ref().map_or((0, 0), |bytes| {
            (bytes.first().copied().unwrap_or(0), bytes.last().copied().unwrap_or(0))
        });
        self.stats.preview_requests.lock().unwrap().push(json!({
            "length": length,
            "first_byte": first_byte,
            "last_byte": last_byte,
            "box": [request.target_width, request.target_height],
            "apply_orientation": request.apply_orientation,
            "source_orientation": request.source_orientation,
            "priority": format!("{:?}", request.priority),
        }));
        let call_index = self.stats.preview_requests.lock().unwrap().len().saturating_sub(1);
        let first_call = call_index == 0 && self.spec.get("first_call").is_some();
        let rule = if first_call {
            &self.spec["first_call"]
        } else {
            self.spec["by_length"]
                .get(length.to_string())
                .unwrap_or(&self.spec["default"])
        };
        if first_call && rule["touch"] == true {
            let path = self
                .physical_path
                .as_deref()
                .expect("touch requires a test-owned physical file");
            set_modified_time(path, Duration::from_secs(60))?;
        }
        self.result(rule)
    }

    fn read_info(&self, _: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::InvalidOperation {
            message: "not used".into(),
        })
    }
}

struct PhysicalGoldenFile {
    directory: PathBuf,
    path: PathBuf,
}

impl PhysicalGoldenFile {
    fn new(name: &str, contents: &[u8]) -> Self {
        static NEXT_ID: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!("photoreview-rs-fallback-{}-{id}", std::process::id()));
        fs::create_dir(&directory).expect("create test-owned fallback directory");
        let path = directory.join(name);
        fs::write(&path, contents).expect("write test-owned fallback fixture");
        set_modified_time(&path, Duration::ZERO).expect("set deterministic initial fixture timestamp");
        Self { directory, path }
    }
}

impl Drop for PhysicalGoldenFile {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

fn set_modified_time(path: &Path, offset: Duration) -> io::Result<()> {
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) + offset;
    OpenOptions::new()
        .write(true)
        .open(path)?
        .set_times(fs::FileTimes::new().set_modified(modified))
}

struct FakeThumbnail {
    spec: Value,
    stats: Arc<AtomicUsize>,
}

impl RawPreviewFallback for FakeThumbnail {
    fn read_jpeg_thumbnail(&self, _: &str, _: RawFormat) -> Result<Vec<u8>, DecodeError> {
        self.stats.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.spec.get("throw") {
            return Err(make_error(error));
        }
        let length = self.spec["bytes"].as_u64().unwrap_or(0) as usize;
        Ok(vec![0; length])
    }
}

fn make_error(value: &Value) -> DecodeError {
    let message = value["message"].as_str().unwrap_or("failure").to_owned();
    match value["type"].as_str().unwrap_or("InvalidData") {
        "InvalidData" => DecodeError::InvalidData { message },
        "Format" | "FileFormat" => DecodeError::Format { message },
        "NotSupported" => DecodeError::NotSupported {
            message,
            user_text: None,
            inner_hresult: value.get("inner_hresult").and_then(Value::as_i64).map(|hr| hr as i32),
        },
        "MissingCodec" => DecodeError::missing_codec(),
        "Canceled" => DecodeError::Canceled,
        "OutOfMemory" => DecodeError::OutOfMemory { message },
        "Io" => DecodeError::Io(io::Error::other(message)),
        "InvalidCast" => DecodeError::InvalidCast { message },
        "Com" => DecodeError::Com {
            hresult: parse_hresult(value),
            message,
        },
        other => panic!("unsupported fake error kind {other}"),
    }
}

fn parse_hresult(value: &Value) -> i32 {
    if let Some(value) = value["hresult"].as_i64() {
        return value as i32;
    }
    value["hresult"]
        .as_str()
        .and_then(|h| u32::from_str_radix(h.trim_start_matches("0x"), 16).ok())
        .unwrap_or(0) as i32
}

fn raw_info(value: &Value) -> RawContainerInfo {
    let format = match value["format"].as_str().unwrap_or("Dng") {
        "Orf" => RawFormat::Orf,
        "Nef" => RawFormat::Nef,
        "Raf" => RawFormat::Raf,
        "Arw" => RawFormat::Arw,
        "Cr2" => RawFormat::Cr2,
        "Cr3" => RawFormat::Cr3,
        "Rw2" => RawFormat::Rw2,
        "Dng" => RawFormat::Dng,
        _ => RawFormat::Unknown,
    };
    let sensor = value["sensor"].as_array().expect("sensor pair");
    let previews = value["previews"]
        .as_array()
        .expect("previews")
        .iter()
        .map(|p| EmbeddedPreview {
            index: p["index"].as_i64().unwrap_or(0) as i32,
            offset: p["offset"].as_i64().expect("preview offset"),
            length: p["length"].as_i64().expect("preview length"),
            kind: EmbeddedPreviewKind::Jpeg,
            width: p["width"].as_i64().unwrap_or(0) as i32,
            height: p["height"].as_i64().unwrap_or(0) as i32,
            color_space: match p["color_space"].as_str().unwrap_or("") {
                "Srgb" => PreviewColorSpace::Srgb,
                "AdobeRgb" => PreviewColorSpace::AdobeRgb,
                _ => PreviewColorSpace::Unknown,
            },
            header_resolved: false,
        })
        .collect();
    let exif_blocks = value["exif_blocks"]
        .as_array()
        .expect("exif blocks")
        .iter()
        .map(|b| ExifBlock {
            offset: b["offset"].as_i64().unwrap_or(0),
            length: b["length"].as_i64().unwrap_or(0),
            is_tiff_header: b["tiff"].as_bool().unwrap_or(false),
            ifd_is_exif: b["ifd_is_exif"].as_bool().unwrap_or(false),
        })
        .collect();
    RawContainerInfo {
        format,
        sensor_width: sensor[0].as_i64().unwrap_or(0) as i32,
        sensor_height: sensor[1].as_i64().unwrap_or(0) as i32,
        orientation: value["orientation"].as_i64().unwrap_or(1) as i32,
        previews,
        exif_blocks,
    }
}

fn fixture_bytes(file: &Value) -> Arc<[u8]> {
    let mut bytes = vec![0; file["size"].as_u64().unwrap_or(0) as usize];
    if let Some(segments) = file["segments"].as_array() {
        for segment in segments {
            let offset = segment["at"].as_u64().expect("segment offset") as usize;
            let hex = segment["hex"].as_str().expect("segment hex").as_bytes();
            for (index, pair) in hex.chunks_exact(2).enumerate() {
                let digit = |b: u8| match b {
                    b'0'..=b'9' => b - b'0',
                    b'a'..=b'f' => b - b'a' + 10,
                    b'A'..=b'F' => b - b'A' + 10,
                    _ => panic!("bad hex"),
                };
                if offset + index >= bytes.len() {
                    bytes.resize(offset + index + 1, 0);
                }
                bytes[offset + index] = digit(pair[0]) * 16 + digit(pair[1]);
            }
        }
    }
    Arc::from(bytes)
}

fn error_type(error: &DecodeError) -> &'static str {
    match error.kind() {
        DecodeError::InvalidData { .. } => "InvalidDataException",
        DecodeError::NotSupported { .. } | DecodeError::MissingCodec { .. } => "NotSupportedException",
        DecodeError::Io(io) if io.kind() == io::ErrorKind::UnexpectedEof => "EndOfStreamException",
        DecodeError::Io(_) => "IOException",
        DecodeError::Canceled => "OperationCanceledException",
        DecodeError::OutOfMemory { .. } => "OutOfMemoryException",
        DecodeError::Format { .. } => "FileFormatException",
        DecodeError::Com { .. } => "COMException",
        DecodeError::InvalidCast { .. } => "InvalidCastException",
        _ => "Other",
    }
}

fn run_case(case: &Value, expected: &Value) {
    let name = case["name"].as_str().expect("name");
    let bytes = fixture_bytes(&case["file"]);
    let io_stats = Arc::new(IoStats::default());
    let decoder_stats = Arc::new(DecoderStats::default());
    let thumbnail_calls = Arc::new(AtomicUsize::new(0));
    let registry = if case["container"]["kind"] == "default" {
        None
    } else {
        let info = raw_info(&case["container"]["info"]);
        Some(Arc::new(RawContainerReaderRegistry::with_readers([
            Box::new(FixedReader {
                info: Some(info),
                stats: Arc::clone(&io_stats),
            }) as Box<dyn RawContainerReader>,
        ])))
    };
    let physical_file = if case["file"]["physical"] == true {
        let filename = case["file"]["name"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{name}.dng"));
        Some(PhysicalGoldenFile::new(
            &filename,
            fixture_bytes(&case["file"]).as_ref(),
        ))
    } else {
        None
    };
    let path = physical_file
        .as_ref()
        .map_or_else(
            || PathBuf::from(format!(r"C:\raw-fallback-fixtures\{name}.dng")),
            |file| file.path.clone(),
        )
        .to_string_lossy()
        .into_owned();
    // The scripted inner decoder changes this test-owned file's timestamp after its first preview read.
    let inner = Arc::new(FakeDecoder {
        spec: case["inner"].clone(),
        stats: Arc::clone(&decoder_stats),
        full: false,
        physical_path: physical_file.as_ref().map(|file| file.path.clone()),
    });
    let decoder = RawDecoder::with_options(
        inner,
        RawDecoderOptions {
            source_reader: Some(Arc::new(MemoryReader {
                bytes,
                stats: Arc::clone(&io_stats),
            })),
            registry,
            preview_fallback: case.get("fallback").filter(|v| !v.is_null()).map(|spec| {
                Arc::new(FakeThumbnail {
                    spec: spec.clone(),
                    stats: Arc::clone(&thumbnail_calls),
                }) as Arc<dyn RawPreviewFallback>
            }),
            no_preview_decoder: case.get("full").filter(|v| !v.is_null()).map(|spec| {
                Arc::new(FakeDecoder {
                    spec: spec.clone(),
                    stats: Arc::clone(&decoder_stats),
                    full: true,
                    physical_path: None,
                }) as Arc<dyn ImageDecoder>
            }),
            ..Default::default()
        },
    );
    let ops = case["ops"].as_array().expect("ops");
    let steps = expected["steps"].as_array().expect("steps");
    assert_eq!(ops.len(), steps.len(), "{name}: steps align");
    for (index, (op, step)) in ops.iter().zip(steps).enumerate() {
        assert_eq!(op["op"], "decode", "{name}: supported op {index}");
        let width = op["box"]["width"]
            .as_i64()
            .or_else(|| op["box"][0].as_i64())
            .unwrap_or(0) as i32;
        let height = op["box"]["height"]
            .as_i64()
            .or_else(|| op["box"][1].as_i64())
            .unwrap_or(0) as i32;
        let prior_preview_attempts = decoder_stats.preview_requests.lock().unwrap().len();
        let request = DecodeRequest::with_box(&path, DecodeBox::new(width, height));
        let result = decoder.decode(&request);
        if let Some(want) = step.get("error") {
            let error = match result {
                Err(error) => error,
                Ok(_) => panic!("{name} step {index}: golden expects error"),
            };
            assert_eq!(want["type"], error_type(&error), "{name} step {index}: {error:?}");
            // `DecodeError::Canceled` is a unit variant, so unlike the C# fake exception it cannot retain a custom message.
            if !matches!(error.kind(), DecodeError::Canceled) {
                assert_eq!(
                    want["message"],
                    error.message().replace(&path, "{path}"),
                    "{name} step {index}"
                );
            }
            if want["localized_key"] == "image.error.rawNoPreview" {
                // C#: RawDecoderNoPreviewFallbackTests.Decode_NoEmbeddedPreviewWithoutAnyFallback_KeepsTheTypedError.
                assert_eq!(
                    error.describe(),
                    "This RAW file has no embedded preview, so it cannot be shown.",
                    "{name} step {index}: localized no-preview description"
                );
            }
        } else {
            let image = result.expect("golden expects decoded image");
            assert_eq!(
                step["ok"]["pixel"],
                json!([image.pixel_width(), image.pixel_height()]),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["original"],
                json!([image.original_width(), image.original_height()]),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["downscaled"],
                json!(image.downscaled()),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["orientation"],
                json!(image.orientation()),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["source_bytes_read"],
                json!(image.source_bytes_read().unwrap_or(0)),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["estimated_bytes"],
                json!(image.estimated_bytes()),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["degraded"],
                json!(image.is_degraded_fallback()),
                "{name} step {index}"
            );
            assert_eq!(
                step["ok"]["embedded_preview"],
                json!(image.embedded_preview_size().unwrap_or((0, 0))),
                "{name} step {index}"
            );
        }
        assert_eq!(
            step["fallback_calls"],
            json!(thumbnail_calls.load(Ordering::SeqCst)),
            "{name} step {index}"
        );
        assert_eq!(
            step["full_calls"],
            json!(decoder_stats.full_calls.load(Ordering::SeqCst)),
            "{name} step {index}"
        );
        assert_eq!(
            step["opens"],
            json!(io_stats.opens.load(Ordering::SeqCst)),
            "{name} step {index}"
        );
        assert_eq!(
            step["stream_bytes_read"],
            json!(io_stats.bytes.load(Ordering::SeqCst)),
            "{name} step {index}"
        );
        assert_eq!(
            step["container_reads_total"],
            json!(io_stats.container_reads.load(Ordering::SeqCst)),
            "{name} step {index}"
        );
        let expected_requests = step["inner_requests"].as_array().expect("inner request trace");
        let observed_requests = decoder_stats.preview_requests.lock().unwrap();
        assert_eq!(
            expected_requests,
            &observed_requests[prior_preview_attempts..],
            "{name} step {index}: full inner DecodeRequest trace"
        );
        // The oracle records source opens and stream bytes per operation; container reads remain cumulative.
        io_stats.opens.store(0, Ordering::SeqCst);
        io_stats.bytes.store(0, Ordering::SeqCst);
    }
}

#[test]
fn golden_raw_decoder_fallback_runs_virtual_fixed_container_cases() {
    let root = golden::repo_root();
    let input: Value =
        serde_json::from_slice(&std::fs::read(root.join("tests/golden-inputs/raw-decoder-fallback.json")).unwrap())
            .unwrap();
    let expected = golden::load("raw-decoder-fallback");
    let cases = input["cases"].as_array().expect("input cases");
    assert_eq!(cases.len(), 75);
    assert_eq!(expected.cases.len(), 75);
    let mut ran = 0;
    let mut gated = Vec::new();
    for (case, expected_case) in cases.iter().zip(&expected.cases) {
        assert_eq!(case["name"], expected_case["name"], "input/golden ordering");
        // Default-registry cases use the real registry against tiny checked-in TIFF fixtures.
        if case["container"]["kind"] != "fixed" && case["container"]["kind"] != "default" {
            gated.push(case["name"].as_str().unwrap_or("?"));
            continue;
        }
        run_case(case, expected_case);
        ran += 1;
    }
    eprintln!("raw-decoder-fallback: ran {ran}/75 cases; gated {gated:?}");
    assert!(
        ran == 75,
        "expected broad fallback integration coverage, got {ran}; gated {}",
        gated.len()
    );
}

fn no_preview_info() -> RawContainerInfo {
    RawContainerInfo {
        format: RawFormat::Dng,
        sensor_width: 0,
        sensor_height: 0,
        orientation: 1,
        previews: Vec::new(),
        exif_blocks: Vec::new(),
    }
}

fn no_preview_decoder(stats: &Arc<DecoderStats>) -> Arc<dyn ImageDecoder> {
    Arc::new(FakeDecoder {
        spec: json!({ "w": 6000, "h": 4000, "original": [6000, 4000] }),
        stats: Arc::clone(stats),
        full: true,
        physical_path: None,
    })
}

fn no_preview_raw_decoder(bytes: Arc<[u8]>, io_stats: &Arc<IoStats>, decoder_stats: &Arc<DecoderStats>) -> RawDecoder {
    let registry = Arc::new(RawContainerReaderRegistry::with_readers([Box::new(FixedReader {
        info: Some(no_preview_info()),
        stats: Arc::clone(io_stats),
    })
        as Box<dyn RawContainerReader>]));
    RawDecoder::with_options(
        Arc::new(FakeDecoder {
            spec: json!({ "default": { "throw": { "type": "InvalidData", "message": "unused" } } }),
            stats: Arc::clone(decoder_stats),
            full: false,
            physical_path: None,
        }),
        RawDecoderOptions {
            source_reader: Some(Arc::new(MemoryReader {
                bytes,
                stats: Arc::clone(io_stats),
            })),
            registry: Some(registry),
            no_preview_decoder: Some(no_preview_decoder(decoder_stats)),
            ..Default::default()
        },
    )
}

#[test]
fn full_decode_without_physical_length_counts_header_bytes() {
    // Mirrors C# RawDecoderMutationGapTests.Decode_FullDecodeOfAFileThatHasNoPhysicalLength_StillCountsTheHeaderBytes.
    let bytes: Arc<[u8]> = Arc::from(vec![0_u8; 4096]);
    let io_stats = Arc::new(IoStats::default());
    let decoder_stats = Arc::new(DecoderStats::default());
    let decoder = no_preview_raw_decoder(Arc::clone(&bytes), &io_stats, &decoder_stats);
    let root = TempRoot::new("full-without-physical-length");
    let path = root.join("missing.dng");
    assert!(!path.exists(), "the virtual path must not exist on disk");

    let image = decoder
        .decode(&DecodeRequest::with_box(path, DecodeBox::new(0, 0)))
        .unwrap();
    let header_bytes = io_stats.bytes.load(Ordering::SeqCst) as i64;

    assert!(header_bytes > 0, "the container header must read source bytes");
    assert_eq!(image.source_bytes_read(), Some(header_bytes));
    assert_eq!(decoder_stats.full_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn full_decode_with_physical_file_counts_file_length_once() {
    const FILE_LENGTH: usize = 4096;
    let physical_file = PhysicalGoldenFile::new("full.dng", &vec![0_u8; FILE_LENGTH]);
    let bytes: Arc<[u8]> = Arc::from(vec![0_u8; FILE_LENGTH]);
    let io_stats = Arc::new(IoStats::default());
    let decoder_stats = Arc::new(DecoderStats::default());
    let decoder = no_preview_raw_decoder(bytes, &io_stats, &decoder_stats);

    let image = decoder
        .decode(&DecodeRequest::with_box(&physical_file.path, DecodeBox::new(0, 0)))
        .unwrap();

    assert!(
        io_stats.bytes.load(Ordering::SeqCst) > 0,
        "the container header must read source bytes"
    );
    assert_eq!(image.source_bytes_read(), Some(FILE_LENGTH as i64));
    assert_eq!(decoder_stats.full_calls.load(Ordering::SeqCst), 1);
}

/// A full decoder that refuses a canceled token.
struct CancellableFull;

impl ImageDecoder for CancellableFull {
    fn decode(&self, _: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        Err(DecodeError::InvalidOperation {
            message: "the token was not handed on".to_owned(),
        })
    }

    fn read_info(&self, _: &str) -> Result<ImageInfo, DecodeError> {
        unreachable!("not read by this test")
    }

    fn as_cancellable(&self) -> Option<&dyn CancellableImageDecoder> {
        Some(self)
    }
}

impl CancellableImageDecoder for CancellableFull {
    fn decode_cancellable(
        &self,
        request: &DecodeRequest,
        token: &CancelToken,
    ) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        if token.is_canceled() {
            Err(DecodeError::Canceled)
        } else {
            self.decode(request)
        }
    }
}

struct NoTexts;

impl RawRoutingTexts for NoTexts {
    fn raw_disabled(&self, file_name: &str) -> String {
        file_name.to_owned()
    }
}

#[test]
fn the_token_of_decode_observing_reaches_the_full_decode_through_the_router() {
    let io_stats = Arc::new(IoStats::default());
    let registry = Arc::new(RawContainerReaderRegistry::with_readers([Box::new(FixedReader {
        info: Some(no_preview_info()),
        stats: Arc::clone(&io_stats),
    })
        as Box<dyn RawContainerReader>]));
    let raw: Arc<dyn ImageDecoder> = Arc::new(RawDecoder::with_options(
        Arc::new(CancellableFull),
        RawDecoderOptions {
            source_reader: Some(Arc::new(MemoryReader {
                bytes: Arc::from(vec![0_u8; 4096]),
                stats: io_stats,
            })),
            registry: Some(registry),
            no_preview_decoder: Some(Arc::new(CancellableFull)),
            ..Default::default()
        },
    ));
    let router = FormatRoutingDecoder::new(Arc::new(CancellableFull), raw, Arc::new(|| true), Arc::new(NoTexts));
    let root = TempRoot::new("observing-token");
    let request = DecodeRequest::with_box(root.join("missing.dng"), DecodeBox::new(320, 320));
    let canceled = CancelToken::new();
    canceled.cancel();

    let result = router.decode_observing(&request, &canceled);

    assert!(matches!(result, Err(DecodeError::Canceled)), "{:?}", result.err());
}

// ---- I/O failures must stay I/O failures ---------------------------------------------------------------------------------

/// Inner decoder that counts its calls and never produces an image.
#[derive(Default)]
struct CountingFailDecoder(AtomicUsize);

impl ImageDecoder for CountingFailDecoder {
    fn decode(&self, _: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(DecodeError::Canceled)
    }

    fn read_info(&self, _: &str) -> Result<ImageInfo, DecodeError> {
        unreachable!("these tests only decode")
    }
}

/// Container info with one already-resolved JPEG preview at bytes 16..48.
fn one_preview_info() -> RawContainerInfo {
    let mut preview = EmbeddedPreview::new(0, 16, 32, EmbeddedPreviewKind::Jpeg, 100, 100, PreviewColorSpace::Srgb);
    preview.header_resolved = true;
    RawContainerInfo {
        format: RawFormat::Dng,
        sensor_width: 100,
        sensor_height: 100,
        orientation: 1,
        previews: vec![preview],
        exif_blocks: Vec::<ExifBlock>::new(),
    }
}

fn single_reader(reader: impl RawContainerReader + 'static) -> Option<Arc<RawContainerReaderRegistry>> {
    Some(Arc::new(RawContainerReaderRegistry::with_readers([
        Box::new(reader) as Box<dyn RawContainerReader>
    ])))
}

fn fixed_preview_reader() -> FixedReader {
    FixedReader {
        info: Some(one_preview_info()),
        stats: Arc::default(),
    }
}

/// Reports the full length on a seek to the end, but the preview open (a buffer of the 32-byte preview) hits EOF at
/// byte 30.
struct ShortPreviewReader;

struct ShortStream {
    cursor: Cursor<Vec<u8>>,
}

impl Read for ShortStream {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.cursor.read(output)
    }
}

impl Seek for ShortStream {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match position {
            SeekFrom::End(0) => Ok(64),
            other => self.cursor.seek(other),
        }
    }
}

impl SourceReader for ShortPreviewReader {
    fn open_source(&self, _: &Path, _: SourceReadPriority, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        let available = if buffer_size == 32 { 30 } else { 64 };
        Ok(Box::new(ShortStream {
            cursor: Cursor::new(vec![7; available]),
        }))
    }
}

// C#: RawDecoder.ReadPreviewRange ("Truncated embedded preview").
#[test]
fn a_preview_cut_short_is_an_unexpected_eof_and_never_reaches_the_inner_decoder() {
    let inner = Arc::new(CountingFailDecoder::default());
    let decoder = RawDecoder::with_options(
        inner.clone(),
        RawDecoderOptions {
            source_reader: Some(Arc::new(ShortPreviewReader)),
            registry: single_reader(fixed_preview_reader()),
            ..Default::default()
        },
    );
    let path = r"C:\raw-fallback-fixtures\short.dng";

    let error = decoder
        .decode(&DecodeRequest::with_box(path, DecodeBox::UNBOUNDED))
        .map(|_| ())
        .expect_err("the preview is truncated");

    let DecodeError::Io(io_error) = error.kind() else {
        panic!("expected an I/O error: {error:?}");
    };
    assert_eq!(io_error.kind(), io::ErrorKind::UnexpectedEof);
    assert_eq!(io_error.to_string(), format!("Truncated embedded preview in {path}"));
    assert_eq!(inner.0.load(Ordering::SeqCst), 0);
}

/// A container reader whose source read failed (card pulled, share gone) after the probe succeeded.
struct LostDeviceReader(Arc<AtomicUsize>);

impl RawContainerReader for LostDeviceReader {
    fn can_read(&self, _: &[u8], _: &str) -> bool {
        true
    }

    fn read(&self, _: &mut dyn RawHeaderSource, _: &CancelToken) -> Result<RawContainerInfo, RawHeaderError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(RawHeaderError::invalid_data_io(
            "header read failed",
            io::Error::new(io::ErrorKind::NotConnected, "device gone"),
        ))
    }
}

// C#: RawDecoder.GetContainerInfo unwraps an inner IOException.
#[test]
fn a_container_read_io_failure_is_not_reported_as_a_corrupt_raw_and_is_not_cached() {
    let reads = Arc::new(AtomicUsize::new(0));
    let decoder = RawDecoder::with_options(
        Arc::new(CountingFailDecoder::default()),
        RawDecoderOptions {
            source_reader: Some(Arc::new(MemoryReader {
                bytes: vec![0; 64].into(),
                stats: Arc::default(),
            })),
            registry: single_reader(LostDeviceReader(Arc::clone(&reads))),
            ..Default::default()
        },
    );

    for attempt in 1..=2 {
        let error = decoder
            .read_info(r"C:\raw-fallback-fixtures\lost.dng")
            .expect_err("the read failed");
        assert!(
            matches!(&error, DecodeError::Io(io) if io.kind() == io::ErrorKind::NotConnected),
            "{error:?}"
        );
        assert!(!error.is_localized(), "no raw_corrupt sentence");
        assert_eq!(reads.load(Ordering::SeqCst), attempt);
    }
}

/// 128 KiB whose second header block cannot be read.
struct LostSecondBlockReader;

struct LostSecondBlock(Cursor<Vec<u8>>);

impl Read for LostSecondBlock {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.0.position() >= 65_536 {
            return Err(io::Error::new(io::ErrorKind::NotConnected, "device gone"));
        }
        self.0.read(output)
    }
}

impl Seek for LostSecondBlock {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.0.seek(position)
    }
}

impl SourceReader for LostSecondBlockReader {
    fn open_source(&self, _: &Path, _: SourceReadPriority, _: usize) -> io::Result<Box<dyn ReadSeek>> {
        Ok(Box::new(LostSecondBlock(Cursor::new(vec![0; 131_072]))))
    }
}

// Rust-only (ADR-D-2026-12-24-preload-failure-memory): the C# type stays, but preload must not remember the file.
#[test]
fn a_preview_header_read_failure_is_invalid_data_marked_transient() {
    let mut info = one_preview_info();
    info.sensor_width = 0;
    info.sensor_height = 0;
    info.previews[0].offset = 70_000;
    info.previews[0].length = 1_000;
    info.previews[0].width = 0;
    info.previews[0].height = 0;
    info.previews[0].header_resolved = false;
    let decoder = RawDecoder::with_options(
        Arc::new(CountingFailDecoder::default()),
        RawDecoderOptions {
            source_reader: Some(Arc::new(LostSecondBlockReader)),
            registry: single_reader(FixedReader {
                info: Some(info),
                stats: Arc::default(),
            }),
            ..Default::default()
        },
    );
    let path = r"C:\raw-fallback-fixtures\lost-preview.dng";

    let read_info = decoder.read_info(path).expect_err("the header read failed");
    let decode = decoder
        .decode(&DecodeRequest::with_box(path, DecodeBox::UNBOUNDED))
        .map(|_| ())
        .expect_err("the header read failed");

    for error in [read_info, decode] {
        assert!(matches!(error.kind(), DecodeError::InvalidData { .. }), "{error:?}");
        assert!(error.is_transient(), "{error:?}");
    }
}

struct DeniedReader;

impl SourceReader for DeniedReader {
    fn open_source(&self, _: &Path, _: SourceReadPriority, _: usize) -> io::Result<Box<dyn ReadSeek>> {
        Err(io::Error::new(io::ErrorKind::PermissionDenied, "locked"))
    }
}

// C#: RawDecoder.DecodePreview lets the SourceBytesCache IOException propagate.
#[test]
fn a_source_bytes_cache_read_failure_keeps_its_io_kind_and_sentence() {
    let root = TempRoot::new("raw-cache-read-failure");
    let path = root.join("locked.dng");
    fs::write(&path, [0_u8; 64]).expect("write the RAW fixture");
    // (cache reader, expected kind, whether the cache attaches its own UI sentence)
    let cases: [(Arc<dyn SourceReader>, io::ErrorKind, bool); 2] = [
        (Arc::new(DeniedReader), io::ErrorKind::PermissionDenied, false),
        (Arc::new(ShortPreviewReader), io::ErrorKind::UnexpectedEof, true),
    ];
    for (cache_reader, kind, has_sentence) in cases {
        let cache = SourceBytesCache::new(1024 * 1024, 0, Some(cache_reader)).expect("cache");
        let inner = Arc::new(CountingFailDecoder::default());
        let decoder = RawDecoder::with_options(
            inner.clone(),
            RawDecoderOptions {
                registry: single_reader(fixed_preview_reader()),
                source_bytes_cache: Some(Arc::new(cache)),
                ..Default::default()
            },
        );

        let error = decoder
            .decode(&DecodeRequest::with_box(&path, DecodeBox::UNBOUNDED))
            .map(|_| ())
            .expect_err("the cache read failed");

        assert!(
            matches!(error.kind(), DecodeError::Io(io) if io.kind() == kind),
            "{error:?}"
        );
        // A sentence only when the cache made one: never the "RAW corrupt" text of the decoder.
        assert_eq!(error.is_localized(), has_sentence, "{error:?}");
        if let Some(text) = error.user_text() {
            assert!(text().starts_with("The file ended unexpectedly"), "{}", text());
        }
        assert_eq!(inner.0.load(Ordering::SeqCst), 0);
    }
}

// Rust-only: C# remembers 256 containers, so it parses a larger folder's headers again on every pass.
#[test]
fn a_second_pass_over_300_raw_files_reads_no_container_header() {
    let container = Arc::new(IoStats::default());
    let source = Arc::new(IoStats::default());
    let decoder = RawDecoder::with_options(
        Arc::new(CountingFailDecoder::default()),
        RawDecoderOptions {
            source_reader: Some(Arc::new(MemoryReader {
                bytes: vec![0; 64].into(),
                stats: Arc::clone(&source),
            })),
            registry: single_reader(FixedReader {
                info: Some(one_preview_info()),
                stats: Arc::clone(&container),
            }),
            ..Default::default()
        },
    );
    let read_all = || {
        for index in 0..300 {
            let path = format!(r"C:\raw-fallback-fixtures\folder\{index:04}.dng");
            decoder.read_info(&path).expect("the container declares a sensor size");
        }
    };

    read_all();
    assert_eq!(container.container_reads.load(Ordering::SeqCst), 300);
    let first_pass_bytes = source.bytes.load(Ordering::SeqCst);
    assert!(first_pass_bytes > 0, "the first pass probes every header");

    read_all();
    assert_eq!(container.container_reads.load(Ordering::SeqCst), 300);
    assert_eq!(source.bytes.load(Ordering::SeqCst), first_pass_bytes);
}
