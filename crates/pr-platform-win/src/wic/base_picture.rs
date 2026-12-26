//! Rust-only: writes and reads the denoised picture of a RAW (`pr_imaging::ai::base_file`) in the blob store. The PNG
//! is encoded into a file while its rows arrive and decoded from the stored file a band at a time.

use std::any::Any;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Cursor, Read, SeekFrom};
use std::os::windows::fs::FileExt;
use std::path::PathBuf;

use pr_core::edit::blob_store::{BlobKey, BlobShape, BlobStore, GetError, MAX_BASE_BYTES, PutError};
use pr_core::sync::CancelToken;
use pr_imaging::ai::StepError;
use pr_imaging::ai::base_file::{self, BaseInfo, PREFIX_LEN, SourceMark};
use pr_imaging::raw_linear::{HighlightMode, LinearImage};
use windows::Win32::Graphics::Imaging::{
    IWICBitmapEncoder, IWICBitmapFrameEncode, WICBitmapEncoderCacheOption, WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::StructuredStorage::IPropertyBag2;

use crate::wic::cache_image::{
    CONTAINER_FORMAT_PNG, PIXEL_FORMAT_48BPP_RGB, PngRows, VENDOR_MICROSOFT, WIC_BITMAP_ENCODER_NO_CACHE,
    guid_from_windows, guid_to_windows, png_rows, rgb16_to_png_row,
};
use crate::wic::interop::{self, Com, ComStream, StreamFault, WicError};

/// Rows decoded at a time.
const BAND_ROWS: usize = 64;
/// Left free beyond the two files.
const DISK_RESERVE: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub enum BaseError {
    Canceled,
    /// The blob store took nothing.
    Store(PutError),
    /// The blob store gave nothing.
    Read(GetError),
    Picture(StepError),
    /// The HRESULT of a failed WIC call.
    Codec(i32),
    Io(io::Error),
    /// Not a denoised picture of this size and highlight mode.
    BadContent,
    /// Made from other sensor data than this photo's.
    OtherPhoto,
}

impl fmt::Display for BaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("operation canceled"),
            Self::Store(error) => error.fmt(f),
            Self::Read(error) => error.fmt(f),
            Self::Picture(error) => error.fmt(f),
            Self::Codec(hresult) => write!(f, "the picture codec failed (0x{hresult:08X})"),
            Self::Io(error) => error.fmt(f),
            Self::BadContent => f.write_str("the denoised picture does not fit the photo"),
            Self::OtherPhoto => f.write_str("the denoised picture was made from another photo"),
        }
    }
}

impl std::error::Error for BaseError {}

impl From<io::Error> for BaseError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

fn codec(error: &WicError) -> BaseError {
    BaseError::Codec(error.hresult())
}

fn com(error: &windows_core::Error) -> BaseError {
    codec(&WicError::from_windows(error))
}

/// Free disk space a [`BaseWriter`] may need for a `width` x `height` picture: its PNG and the copy in the blob store,
/// neither compressed at all.
#[must_use]
pub fn needed_bytes(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(2 * 6)
        .saturating_add(DISK_RESERVE)
}

/// The most a stored picture of this size can take, uncompressed, with room for what PNG and the blob add.
fn largest_stored(width: u32, height: u32) -> u64 {
    let samples = u64::from(width).saturating_mul(u64::from(height)).saturating_mul(6);
    samples
        .saturating_add(samples / 1000)
        // One filter byte a row.
        .saturating_add(u64::from(height))
        .saturating_add(64 * 1024)
}

/// Removes the file when dropped.
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        // A failure leaves a file no key names.
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A PNG being written row by row. Dropping it removes its temporary file.
pub struct BaseWriter {
    // Released in this order: the encoder before its stream, and the file is closed before it is removed.
    frame: Com<IWICBitmapFrameEncode>,
    encoder: Com<IWICBitmapEncoder>,
    stream: ComStream,
    temp: TempFile,
    rows: PngRows,
    width: u32,
    height: u32,
    written: u32,
    bytes: Vec<u8>,
}

impl fmt::Debug for BaseWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BaseWriter")
            .field("temp", &self.temp.0)
            .finish_non_exhaustive()
    }
}

impl BaseWriter {
    /// Starts a PNG of `width` x `height` pixels in `temp`, which must not exist; its folder must. A size the blob
    /// store could not take is refused here, before any work is done for it.
    pub fn create(temp: PathBuf, width: u32, height: u32) -> Result<Self, BaseError> {
        if largest_stored(width, height) > MAX_BASE_BYTES {
            return Err(BaseError::Store(PutError::Invalid));
        }
        let file = OpenOptions::new().read(true).write(true).create_new(true).open(&temp)?;
        let temp = TempFile(temp);
        let stream = ComStream::from_file(file);
        let factory = interop::create_factory().map_err(|e| codec(&e))?;
        let container = guid_to_windows(&CONTAINER_FORMAT_PNG);
        let vendor = guid_to_windows(&VENDOR_MICROSOFT);
        // SAFETY: `factory` is a live `IWICImagingFactory`; both GUID pointers are valid for the call.
        let encoder: Com<IWICBitmapEncoder> =
            Com::adopt(unsafe { factory.CreateEncoder(&container, &vendor) }).map_err(|e| codec(&e))?;
        let istream = stream.istream();
        // SAFETY: `encoder` is a live encoder; `istream` is a live COM stream and the encoder keeps its own reference.
        unsafe {
            encoder.Initialize(
                &istream,
                WICBitmapEncoderCacheOption(WIC_BITMAP_ENCODER_NO_CACHE as i32),
            )
        }
        .map_err(|e| com(&e))?;
        let mut frame_out: Option<IWICBitmapFrameEncode> = None;
        let mut options_out: Option<IPropertyBag2> = None;
        // SAFETY: `encoder` is initialised; both out pointers refer to valid `Option` locals.
        unsafe { encoder.CreateNewFrame(&mut frame_out, &mut options_out) }.map_err(|e| com(&e))?;
        let frame = Com::adopt(frame_out.ok_or_else(windows_core::Error::empty)).map_err(|e| codec(&e))?;
        let options = Com::adopt(options_out.ok_or_else(windows_core::Error::empty)).map_err(|e| codec(&e))?;
        let mut accepted = guid_to_windows(&PIXEL_FORMAT_48BPP_RGB);
        // SAFETY: `frame` is a live frame encoder and `options` the bag it handed out; `accepted` is a valid in/out GUID.
        unsafe {
            frame.Initialize(&*options).map_err(|e| com(&e))?;
            frame.SetSize(width, height).map_err(|e| com(&e))?;
            frame.SetPixelFormat(&mut accepted).map_err(|e| com(&e))?;
        }
        let rows = png_rows(true, &guid_from_windows(&accepted)).ok_or(BaseError::BadContent)?;
        Ok(Self {
            frame,
            encoder,
            stream,
            temp,
            rows,
            width,
            height,
            written: 0,
            bytes: Vec::new(),
        })
    }

    /// Whole rows of red, green, blue samples, below the ones already written.
    pub fn write_rows(&mut self, samples: &[u16]) -> Result<(), BaseError> {
        let row = usize::try_from(self.width)
            .ok()
            .and_then(|width| width.checked_mul(3))
            .filter(|&row| row > 0 && samples.len() % row == 0)
            .ok_or(BaseError::BadContent)?;
        let lines = u32::try_from(samples.len() / row)
            .ok()
            .filter(|&lines| lines <= self.height - self.written)
            .ok_or(BaseError::BadContent)?;
        let stride = row
            .checked_mul(2)
            .and_then(|bytes| u32::try_from(bytes).ok())
            .ok_or(BaseError::BadContent)?;
        if lines == 0 {
            return Ok(());
        }
        self.bytes.resize(samples.len() * 2, 0);
        rgb16_to_png_row(self.rows, samples, &mut self.bytes).ok_or(BaseError::BadContent)?;
        // SAFETY: `frame` is configured; `bytes` is `lines` rows of `stride` initialised bytes.
        unsafe { self.frame.WritePixels(lines, stride, &self.bytes) }.map_err(|e| com(&e))?;
        self.written += lines;
        Ok(())
    }

    /// Ends the PNG and stores it with `info` in front; returns its key. Every row must have been written.
    pub fn finish(self, blobs: &BlobStore, info: BaseInfo) -> Result<BlobKey, BaseError> {
        if self.written != self.height {
            return Err(BaseError::BadContent);
        }
        // SAFETY: `frame` and `encoder` are live and fully written.
        unsafe {
            self.frame.Commit().map_err(|e| com(&e))?;
            self.encoder.Commit().map_err(|e| com(&e))?;
        }
        // A write the file refused, should the encoder not say so itself.
        if let Some(StreamFault::Io(error)) = self.stream.take_last_fault() {
            return Err(BaseError::Io(error));
        }
        let Self {
            frame,
            encoder,
            stream,
            temp,
            width,
            height,
            ..
        } = self;
        drop(frame);
        drop(encoder);
        // Closes the file.
        drop(stream);
        let file = File::open(&temp.0)?;
        let length = (PREFIX_LEN as u64).saturating_add(file.metadata()?.len());
        let mut source = Cursor::new(info.encode()).chain(file);
        let shape = BlobShape {
            width,
            height,
            source_width: width,
            source_height: height,
        };
        blobs.put_base(shape, length, &mut source).map_err(BaseError::Store)
    }
}

/// Keeps the prefix of a base picture and counts the rest.
#[derive(Default)]
struct PrefixSink {
    prefix: Vec<u8>,
    total: u64,
}

impl io::Write for PrefixSink {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let part = data.len().min(PREFIX_LEN.saturating_sub(self.prefix.len()));
        self.prefix.extend_from_slice(&data[..part]);
        self.total += data.len() as u64;
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The `length` bytes of `file` from `start`, read-only, as WIC sees the PNG inside a stored blob.
struct FilePart {
    file: File,
    start: u64,
    length: u64,
    position: u64,
}

fn read_only() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "Stream does not support writing.")
}

impl interop::StreamBackend for FilePart {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.length.saturating_sub(self.position);
        let want = usize::try_from(left).map_or(buf.len(), |left| left.min(buf.len()));
        if want == 0 {
            return Ok(0);
        }
        let read = self.file.seek_read(&mut buf[..want], self.start + self.position)?;
        self.position += read as u64;
        Ok(read)
    }

    fn write_all(&mut self, _data: &[u8]) -> io::Result<()> {
        Err(read_only())
    }

    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        };
        self.position = target.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.position)
    }

    fn set_len(&mut self, _len: u64) -> io::Result<()> {
        Err(read_only())
    }

    fn len(&mut self) -> io::Result<u64> {
        Ok(self.length)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any + Send> {
        self
    }
}

/// Mixes the denoised picture of `key` into `image` with `strength` percent of it; 0 reads nothing and leaves `image`
/// as it is. The file is checked whole before a pixel changes; after any other error or a cancel, throw `image` away.
pub fn apply_denoised(
    blobs: &BlobStore,
    key: BlobKey,
    image: &mut LinearImage,
    highlight: HighlightMode,
    strength: u8,
    cancel: &CancelToken,
) -> Result<(), BaseError> {
    if strength == 0 {
        return Ok(());
    }
    let canceled = || {
        if cancel.is_canceled() {
            Err(BaseError::Canceled)
        } else {
            Ok(())
        }
    };
    canceled()?;
    // The file is read once to check it and once to decode it; it is never held whole.
    let mut checked = PrefixSink::default();
    let shape = blobs.get_base(key, &mut checked).map_err(BaseError::Read)?;
    let info = BaseInfo::parse(&checked.prefix)
        .filter(|info| info.highlight == highlight && checked.total >= PREFIX_LEN as u64)
        .ok_or(BaseError::BadContent)?;
    let width = u32::try_from(image.width).map_err(|_| BaseError::BadContent)?;
    let height = u32::try_from(image.height).map_err(|_| BaseError::BadContent)?;
    if (shape.width, shape.height) != (width, height) {
        return Err(BaseError::BadContent);
    }
    if !info.source.fits(&SourceMark::of(image)) {
        return Err(BaseError::OtherPhoto);
    }
    let file = File::open(blobs.path(key))?;
    let length = checked.total - PREFIX_LEN as u64;
    // The PNG ends the file.
    let start = file
        .metadata()?
        .len()
        .checked_sub(length)
        .ok_or(BaseError::BadContent)?;
    let stream = ComStream::new(Box::new(FilePart {
        file,
        start,
        length,
        position: 0,
    }));
    let factory = interop::create_factory().map_err(|e| codec(&e))?;
    let decoder = interop::create_decoder_from_stream(&factory, &stream.istream(), WICDecodeMetadataCacheOnDemand)
        .map_err(|e| codec(&e))?;
    let frame = interop::get_frame(&decoder, 0).map_err(|e| codec(&e))?;
    let (mut stored_width, mut stored_height) = (0u32, 0u32);
    // SAFETY: `frame` is a live frame; both out pointers are valid `u32` locals.
    unsafe { frame.GetSize(&mut stored_width, &mut stored_height) }.map_err(|e| com(&e))?;
    // SAFETY: `frame` is a live frame; no pointer is passed.
    let format = unsafe { frame.GetPixelFormat() }.map_err(|e| com(&e))?;
    let order = png_rows(true, &guid_from_windows(&format)).ok_or(BaseError::BadContent)?;
    if (stored_width, stored_height) != (width, height) {
        return Err(BaseError::BadContent);
    }

    let row_bytes = (width as usize).checked_mul(6).ok_or(BaseError::BadContent)?;
    let stride = u32::try_from(row_bytes).map_err(|_| BaseError::BadContent)?;
    let mut bytes = vec![0u8; row_bytes.checked_mul(BAND_ROWS).ok_or(BaseError::BadContent)?];
    let mut samples: Vec<u16> = Vec::new();
    for first in (0..height as usize).step_by(BAND_ROWS) {
        canceled()?;
        let lines = BAND_ROWS.min(height as usize - first);
        let rect = WICRect {
            X: 0,
            // Both are below the height, which came from an `i32`.
            Y: first as i32,
            Width: image.width,
            Height: lines as i32,
        };
        let band = &mut bytes[..lines * row_bytes];
        // SAFETY: `frame` is a live frame; `rect` lies inside it and `band` holds `Height` rows of `stride` bytes.
        unsafe { frame.CopyPixels(&rect, stride, band) }.map_err(|e| com(&e))?;
        samples.clear();
        samples.extend(band.chunks_exact(2).map(|pair| u16::from_ne_bytes([pair[0], pair[1]])));
        if order == PngRows::Bgr48 {
            for pixel in samples.chunks_exact_mut(3) {
                pixel.swap(0, 2);
            }
        }
        base_file::mix_rows(image, first, &samples, info.scale, strength).map_err(BaseError::Picture)?;
    }
    Ok(())
}
