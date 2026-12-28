//! Rust-only (no C# counterpart): video playback with the Media Engine of Windows (`IMFMediaEngine`, frame-server mode)
//! and only the codecs Windows has installed.
//!
//! [`MediaEnginePlayer`] only sends commands to its thread. The thread owns everything of Media Foundation and a D3D11
//! device of its own (the photo renderer's device is never touched). The video file is only ever read.

use std::fmt;
use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pr_app::video::{
    FrameSlot, PauseHandle, PlayerEvent, PlayerEventSink, VideoFailure, VideoFrame, VideoInfo, VideoPlayer,
};
use windows::Win32::Foundation::{E_ACCESSDENIED, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MFMediaEngineClassFactory, IMFAttributes, IMFDXGIDeviceManager, IMFMediaEngineClassFactory, IMFMediaEngineEx,
    IMFMediaEngineNotify, IMFMediaEngineNotify_Impl, MF_E_INVALID_STREAM_DATA, MF_E_INVALIDMEDIATYPE,
    MF_E_TOPO_CODEC_NOT_FOUND, MF_E_UNSUPPORTED_BYTESTREAM_TYPE, MF_E_UNSUPPORTED_FORMAT, MF_MEDIA_ENGINE_CALLBACK,
    MF_MEDIA_ENGINE_DXGI_MANAGER, MF_MEDIA_ENGINE_EVENT_ENDED, MF_MEDIA_ENGINE_EVENT_ERROR,
    MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY, MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA, MF_MEDIA_ENGINE_EVENT_SEEKED,
    MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_FRAME_SIZE, MF_MT_VIDEO_ROTATION, MF_VERSION,
    MFARGB, MFSTARTUP_FULL,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::{BSTR, HRESULT, Interface};
use windows_core::implement;

use crate::gfx::com::{DXGI_ERROR_DEVICE_REMOVED_HRESULT, DXGI_ERROR_DEVICE_RESET_HRESULT};
use crate::gfx::d3d11::{DriverKind, create_device};
use crate::video::mfplat;
use crate::wic::interop::ComStream;

/// The long side of a picture is never longer than this.
const MAX_SIDE: u32 = 2560;
/// How often the engine is asked for a new picture while one is wanted.
const POLL: Duration = Duration::from_millis(8);
/// How often the time is reported while no new picture reports it.
const REPORT: Duration = Duration::from_millis(200);
/// Failed pictures in a row before the video counts as broken.
const MAX_FRAME_ERRORS: u32 = 30;
/// Buffers kept for reuse.
const POOL_SIZE: usize = 4;
/// How long dropping the player waits for its thread.
const JOIN_LIMIT: Duration = Duration::from_secs(3);

/// `HRESULT_FROM_WIN32` of file not found, path not found and sharing violation.
const FILE_ERRORS: [HRESULT; 3] = [
    HRESULT(0x8007_0002_u32 as i32),
    HRESULT(0x8007_0003_u32 as i32),
    HRESULT(0x8007_0020_u32 as i32),
];

#[derive(Debug)]
enum Command {
    Open(String, u64),
    Play,
    Pause,
    Seek(Duration),
    Muted(bool),
    TargetSize(u32, u32),
    Close,
}

/// What the engine says from its own threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Signal {
    Metadata,
    FirstFrame,
    Seeked,
    Ended,
    Error { code: u32, hr: HRESULT },
}

#[derive(Debug)]
enum Msg {
    Command(Command),
    /// `epoch` names the engine that spoke: one that was replaced is not listened to.
    Signal {
        epoch: u64,
        signal: Signal,
    },
    Quit,
}

/// What the engine knows once the container is read.
#[derive(Debug, Clone)]
struct Metadata {
    info: VideoInfo,
    has_video: bool,
    /// The file has a sound stream the engine cannot play.
    audio_missing: bool,
    /// The picture as shown, turned.
    display: (u32, u32),
    /// Quarter turns clockwise the engine leaves to the copy.
    turns: u8,
}

enum FrameError {
    DeviceLost,
    Other,
}

/// One open video. Dropping it shuts the engine down and closes the file.
trait Engine {
    fn play(&mut self);
    fn pause(&mut self);
    fn seek(&mut self, time: Duration);
    /// A seek is not finished yet.
    fn seeking(&self) -> bool;
    fn set_muted(&mut self, muted: bool);
    fn position(&self) -> Duration;
    fn metadata(&mut self) -> Metadata;
    /// The time stamp of the picture the engine holds for presentation.
    fn tick(&mut self) -> Option<i64>;
    /// Draws the current picture, `size` as stored, and writes it turned into `pixels`.
    fn frame(&mut self, size: (u32, u32), turns: u8, pixels: &mut [u8]) -> Result<(), FrameError>;
}

trait Backend {
    type Engine: Engine;
    fn create(&mut self, path: &str, epoch: u64) -> Result<Self::Engine, VideoFailure>;
}

/// The player state, on the player's thread.
struct Core<B: Backend> {
    backend: B,
    engine: Option<B::Engine>,
    sink: PlayerEventSink,
    slot: Arc<FrameSlot>,
    pool: FramePool,
    path: String,
    generation: u64,
    epoch: u64,
    meta: Option<Metadata>,
    target: (u32, u32),
    muted: bool,
    playing: bool,
    ready_sent: bool,
    /// The engine holds a picture that can be drawn again.
    has_picture: bool,
    redraw: bool,
    last_pts: Option<i64>,
    reported: Option<Instant>,
    frame_errors: u32,
    rebuilt: bool,
    resume_at: Option<Duration>,
}

impl<B: Backend> Core<B> {
    fn new(backend: B, sink: PlayerEventSink, slot: Arc<FrameSlot>) -> Self {
        Self {
            backend,
            engine: None,
            sink,
            slot,
            pool: FramePool::default(),
            path: String::new(),
            generation: 0,
            epoch: 0,
            meta: None,
            target: (0, 0),
            muted: false,
            playing: false,
            ready_sent: false,
            has_picture: false,
            redraw: false,
            last_pts: None,
            reported: None,
            frame_errors: 0,
            rebuilt: false,
            resume_at: None,
        }
    }

    fn handle(&mut self, message: Msg) {
        match message {
            Msg::Command(command) => self.command(command),
            Msg::Signal { epoch, signal } if epoch == self.epoch && self.engine.is_some() => self.signal(signal),
            Msg::Signal { .. } | Msg::Quit => {}
        }
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Open(path, generation) => self.open(path, generation),
            Command::Play => {
                self.playing = true;
                self.last_pts = None;
                if let Some(engine) = &mut self.engine {
                    engine.play();
                }
            }
            Command::Pause => {
                self.playing = false;
                if let Some(engine) = &mut self.engine {
                    engine.pause();
                }
            }
            Command::Seek(time) => {
                self.last_pts = None;
                if let Some(engine) = &mut self.engine {
                    engine.seek(time);
                }
            }
            Command::Muted(muted) => {
                self.muted = muted;
                if let Some(engine) = &mut self.engine {
                    engine.set_muted(muted);
                }
            }
            Command::TargetSize(width, height) => {
                if self.target != (width, height) {
                    self.target = (width, height);
                    self.redraw = self.has_picture;
                }
            }
            Command::Close => self.close(),
        }
    }

    fn open(&mut self, path: String, generation: u64) {
        self.release();
        self.slot.clear();
        self.path = path;
        self.generation = generation;
        self.playing = false;
        self.ready_sent = false;
        self.rebuilt = false;
        self.resume_at = None;
        self.start();
    }

    /// Makes an engine for the current path.
    fn start(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        match self.backend.create(&self.path, self.epoch) {
            Ok(mut engine) => {
                engine.set_muted(self.muted);
                self.engine = Some(engine);
            }
            Err(failure) => self.fail(failure),
        }
    }

    fn release(&mut self) {
        self.engine = None;
        self.meta = None;
        self.has_picture = false;
        self.redraw = false;
        self.last_pts = None;
        self.reported = None;
        self.frame_errors = 0;
    }

    fn close(&mut self) {
        self.release();
        self.playing = false;
        self.slot.clear();
        self.released();
    }

    fn released(&self) {
        (self.sink)(PlayerEvent::Released {
            generation: self.generation,
        });
    }

    fn fail(&mut self, failure: VideoFailure) {
        self.release();
        self.playing = false;
        self.report_failure(failure);
    }

    fn report_failure(&self, failure: VideoFailure) {
        (self.sink)(PlayerEvent::Failed {
            generation: self.generation,
            failure,
        });
    }

    fn report_position(&self) {
        if let Some(engine) = &self.engine {
            (self.sink)(PlayerEvent::Position {
                generation: self.generation,
                time: engine.position(),
            });
        }
    }

    /// The device is gone: once per open, a new engine goes on where the old one was.
    fn rebuild(&mut self) {
        if self.rebuilt {
            self.fail(VideoFailure::NoDevice);
            return;
        }
        self.rebuilt = true;
        // Without metadata the old engine never played: a position already waiting to be resumed stays.
        if self.meta.is_some() {
            self.resume_at = self.engine.as_ref().map(Engine::position);
        }
        self.release();
        self.start();
    }

    fn signal(&mut self, signal: Signal) {
        match signal {
            Signal::Metadata => self.loaded(),
            Signal::FirstFrame => {
                self.has_picture = true;
                self.redraw = true;
            }
            Signal::Seeked => {
                self.last_pts = None;
                self.redraw = self.has_picture;
            }
            Signal::Ended => {
                self.playing = false;
                self.report_position();
                (self.sink)(PlayerEvent::Ended {
                    generation: self.generation,
                });
            }
            Signal::Error { hr, .. } if is_device_lost(hr) => self.rebuild(),
            Signal::Error { code, hr } => self.fail(failure_of(code, hr)),
        }
    }

    fn loaded(&mut self) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        if self.meta.is_some() {
            return;
        }
        let meta = engine.metadata();
        if !meta.has_video {
            self.fail(VideoFailure::Unsupported);
            return;
        }
        if let Some(time) = self.resume_at.take() {
            engine.seek(time);
            if self.playing {
                engine.play();
            }
        }
        let audio_missing = meta.audio_missing;
        let info = meta.info.clone();
        self.meta = Some(meta);
        if !self.ready_sent {
            self.ready_sent = true;
            (self.sink)(PlayerEvent::Ready {
                generation: self.generation,
                info,
            });
            if audio_missing {
                self.report_failure(VideoFailure::NoAudio);
            }
        }
    }

    /// How long the thread may sleep before the next [`pump`](Self::pump); `None`: until a message comes.
    fn wait(&self) -> Option<Duration> {
        let engine = self.engine.as_ref()?;
        (self.meta.is_some() && (self.redraw || self.playing || engine.seeking())).then_some(POLL)
    }

    /// Draws a picture when one is due and reports the time while playing.
    fn pump(&mut self, now: Instant) {
        let (Some(engine), Some(meta)) = (&mut self.engine, &self.meta) else {
            return;
        };
        let mut due = self.redraw;
        // Frame-server mode: a paused engine may not finish a seek until it is asked for a picture. The picture
        // itself is drawn on the seeked signal.
        if !self.playing && engine.seeking() {
            let _ = engine.tick();
        }
        if self.playing
            && let Some(pts) = engine.tick()
            && is_new_picture(self.last_pts, pts)
        {
            self.last_pts = Some(pts);
            due = true;
        }
        let (display, turns) = (meta.display, meta.turns);
        if due {
            self.redraw = false;
            self.draw(display, turns, now);
        } else if self.playing
            && self
                .reported
                .is_none_or(|at| now.saturating_duration_since(at) >= REPORT)
        {
            self.reported = Some(now);
            self.report_position();
        }
    }

    fn draw(&mut self, display: (u32, u32), turns: u8, now: Instant) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        let (width, height) = frame_size(display, self.target);
        if width == 0 || height == 0 {
            return;
        }
        let stored = turned((width, height), turns);
        let length = width as usize * height as usize * 4;
        match self.pool.fill(length, |pixels| engine.frame(stored, turns, pixels)) {
            Ok(pixels) => {
                self.frame_errors = 0;
                self.slot.put(VideoFrame {
                    pixels,
                    width,
                    height,
                    generation: self.generation,
                });
                self.reported = Some(now);
                self.report_position();
            }
            Err(FrameError::DeviceLost) => self.rebuild(),
            Err(FrameError::Other) => {
                self.frame_errors += 1;
                if self.frame_errors >= MAX_FRAME_ERRORS {
                    self.fail(VideoFailure::Decode);
                } else {
                    self.redraw = true;
                }
            }
        }
    }
}

/// Picture buffers; one is used again once only the pool holds it.
#[derive(Default)]
struct FramePool {
    buffers: Vec<Arc<Vec<u8>>>,
}

impl FramePool {
    fn fill<E>(&mut self, length: usize, fill: impl FnOnce(&mut [u8]) -> Result<(), E>) -> Result<Arc<Vec<u8>>, E> {
        let mut buffer = match self.buffers.iter().position(|held| Arc::strong_count(held) == 1) {
            Some(free) => self.buffers.swap_remove(free),
            None => {
                if self.buffers.len() >= POOL_SIZE {
                    // Its readers keep it alive; the pool only forgets it.
                    self.buffers.swap_remove(0);
                }
                Arc::default()
            }
        };
        let pixels = Arc::make_mut(&mut buffer);
        pixels.resize(length, 0);
        let filled = fill(pixels);
        self.buffers.push(Arc::clone(&buffer));
        filled.map(|()| buffer)
    }
}

/// A sample without a new picture leaves the time stamp as it was, or zero. Zero is never taken, even as the first
/// one: the picture at time zero is drawn on the first-frame and seeked signals.
fn is_new_picture(last: Option<i64>, pts: i64) -> bool {
    pts != 0 && last != Some(pts)
}

/// The size to draw at: the shown picture fitted into `target` (none when a side is zero), never enlarged, long side at
/// most [`MAX_SIDE`].
fn frame_size(display: (u32, u32), target: (u32, u32)) -> (u32, u32) {
    let (width, height) = display;
    if width == 0 || height == 0 {
        return (0, 0);
    }
    let mut scale = (f64::from(MAX_SIDE) / f64::from(width.max(height))).min(1.0);
    if target.0 != 0 && target.1 != 0 {
        scale = scale
            .min(f64::from(target.0) / f64::from(width))
            .min(f64::from(target.1) / f64::from(height));
    }
    // Both products are at most `MAX_SIDE`, so the casts cannot truncate.
    let side = |length: u32| ((f64::from(length) * scale).round() as u32).max(1);
    (side(width), side(height))
}

/// `size` with its sides swapped by an odd number of quarter turns.
fn turned(size: (u32, u32), turns: u8) -> (u32, u32) {
    if turns % 2 == 1 { (size.1, size.0) } else { size }
}

/// Quarter turns the copy has to make. The engine turned the picture itself when its own size is the stored size with
/// the sides swapped; a half turn or a square picture cannot show that, and is turned here.
fn turns_left(rotation: u16, stored: (u32, u32), native: (u32, u32)) -> u8 {
    let quarter = rotation % 180 == 90;
    if quarter && stored.0 != stored.1 && native == (stored.1, stored.0) {
        return 0;
    }
    ((rotation / 90) % 4) as u8
}

/// `MF_MT_VIDEO_ROTATION` counts counter-clockwise; [`VideoInfo::rotation`] clockwise.
fn clockwise(counter_clockwise: u32) -> u16 {
    match counter_clockwise {
        90 => 270,
        180 => 180,
        270 => 90,
        _ => 0,
    }
}

/// Copies a BGRA picture of `size` with rows `pitch` bytes apart into `pixels` (rows without padding), turned `turns`
/// quarter turns clockwise and made opaque.
fn copy_turned(source: &[u8], pitch: usize, size: (usize, usize), turns: u8, pixels: &mut [u8]) {
    let (width, height) = size;
    if width == 0 || height == 0 {
        return;
    }
    let row_width = if turns % 2 == 1 { height } else { width };
    for (y, row) in pixels.chunks_exact_mut(row_width * 4).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let (from_x, from_y) = match turns % 4 {
                0 => (x, y),
                1 => (y, height - 1 - x),
                2 => (width - 1 - x, height - 1 - y),
                _ => (width - 1 - y, x),
            };
            let from = from_y * pitch + from_x * 4;
            pixel.copy_from_slice(&source[from..from + 4]);
            pixel[3] = 255;
        }
    }
}

fn is_device_lost(hr: HRESULT) -> bool {
    hr.0 == DXGI_ERROR_DEVICE_REMOVED_HRESULT || hr.0 == DXGI_ERROR_DEVICE_RESET_HRESULT
}

/// `code` is an `MF_MEDIA_ENGINE_ERR`, zero when only the HRESULT is known.
fn failure_of(code: u32, hr: HRESULT) -> VideoFailure {
    match hr {
        MF_E_UNSUPPORTED_BYTESTREAM_TYPE
        | MF_E_TOPO_CODEC_NOT_FOUND
        | MF_E_UNSUPPORTED_FORMAT
        | MF_E_INVALIDMEDIATYPE => return VideoFailure::Unsupported,
        MF_E_INVALID_STREAM_DATA => return VideoFailure::Decode,
        E_ACCESSDENIED => return VideoFailure::Io,
        DXGI_ERROR_UNSUPPORTED => return VideoFailure::NoDevice,
        _ => {}
    }
    if FILE_ERRORS.contains(&hr) {
        return VideoFailure::Io;
    }
    if is_device_lost(hr) {
        return VideoFailure::NoDevice;
    }
    match code {
        // Aborted, network.
        1 | 2 => VideoFailure::Io,
        // Source not supported, encrypted.
        4 | 5 => VideoFailure::Unsupported,
        _ => VideoFailure::Decode,
    }
}

/// COM (multithreaded) and Media Foundation on the player's thread, each undone only when it was done.
struct Platform {
    com: bool,
    media_foundation: bool,
}

impl Platform {
    fn start() -> Self {
        // SAFETY: no pointers; a success is balanced by `CoUninitialize` in `drop` on this same thread.
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        // A success is balanced by `mfplat::shutdown` in `drop`. Fails when Windows has no `mfplat.dll` (N editions).
        let media_foundation = com && mfplat::startup(MF_VERSION, MFSTARTUP_FULL).is_ok();
        Self { com, media_foundation }
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        if self.media_foundation {
            // Balances the successful `mfplat::startup`; every object of the thread was dropped before.
            let _ = mfplat::shutdown();
        }
        if self.com {
            // SAFETY: balances the successful `CoInitializeEx` of this thread.
            unsafe { CoUninitialize() };
        }
    }
}

#[implement(IMFMediaEngineNotify)]
struct Notify {
    messages: Sender<Msg>,
    epoch: u64,
}

impl IMFMediaEngineNotify_Impl for Notify_Impl {
    fn EventNotify(&self, event: u32, param1: usize, param2: u32) -> windows::core::Result<()> {
        if let Some(signal) = signal_of(event, param1, param2) {
            let _ = self.messages.send(Msg::Signal {
                epoch: self.epoch,
                signal,
            });
        }
        Ok(())
    }
}

fn signal_of(event: u32, param1: usize, param2: u32) -> Option<Signal> {
    let is = |known: i32| u32::try_from(known) == Ok(event);
    if is(MF_MEDIA_ENGINE_EVENT_LOADEDMETADATA.0) {
        Some(Signal::Metadata)
    } else if is(MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0) {
        Some(Signal::FirstFrame)
    } else if is(MF_MEDIA_ENGINE_EVENT_SEEKED.0) {
        Some(Signal::Seeked)
    } else if is(MF_MEDIA_ENGINE_EVENT_ENDED.0) {
        Some(Signal::Ended)
    } else if is(MF_MEDIA_ENGINE_EVENT_ERROR.0) {
        Some(Signal::Error {
            code: u32::try_from(param1).unwrap_or(0),
            // The same 32 bits: an HRESULT passed as a DWORD.
            hr: HRESULT(param2 as i32),
        })
    } else {
        None
    }
}

struct MfBackend {
    messages: Sender<Msg>,
    platform_ready: bool,
}

impl Backend for MfBackend {
    type Engine = MfEngine;

    fn create(&mut self, path: &str, epoch: u64) -> Result<MfEngine, VideoFailure> {
        if !self.platform_ready {
            return Err(VideoFailure::Unsupported);
        }
        // The default share mode of `File` allows reading, writing and deleting by others.
        let file = File::open(path).map_err(|_| VideoFailure::Io)?;
        let notify: IMFMediaEngineNotify = Notify {
            messages: self.messages.clone(),
            epoch,
        }
        .into();
        MfEngine::new(file, path, &notify)
    }
}

/// The texture the engine draws into and the one the CPU reads.
struct Surfaces {
    size: (u32, u32),
    target: ID3D11Texture2D,
    staging: ID3D11Texture2D,
}

struct MfEngine {
    engine: IMFMediaEngineEx,
    /// Disposes the file when dropped, whoever still holds the COM stream.
    stream: ComStream,
    _manager: IMFDXGIDeviceManager,
    surfaces: Option<Surfaces>,
    context: ID3D11DeviceContext,
    device: ID3D11Device,
}

fn engine_failure(error: windows::core::Error) -> VideoFailure {
    failure_of(0, error.code())
}

impl MfEngine {
    fn new(file: File, path: &str, notify: &IMFMediaEngineNotify) -> Result<Self, VideoFailure> {
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        // Hardware only: without it the file is left to another program.
        let device = create_device(DriverKind::Hardware, flags)
            .map_err(|_| VideoFailure::NoDevice)?
            .device;
        let multithread: ID3D11Multithread = device.cast().map_err(|_| VideoFailure::NoDevice)?;
        // SAFETY: a live interface of the device; the call takes a flag only.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        // SAFETY: the device is live; the context is returned as an owned interface.
        let context = unsafe { device.GetImmediateContext() }.map_err(|_| VideoFailure::NoDevice)?;
        let mut token = 0;
        let mut manager: Option<IMFDXGIDeviceManager> = None;
        mfplat::create_dxgi_device_manager(&mut token, &mut manager).map_err(|_| VideoFailure::NoDevice)?;
        let manager = manager.ok_or(VideoFailure::NoDevice)?;
        // SAFETY: `device` is live and `token` is the one of this manager.
        unsafe { manager.ResetDevice(&device, token) }.map_err(|_| VideoFailure::NoDevice)?;

        let mut attributes: Option<IMFAttributes> = None;
        mfplat::create_attributes(&mut attributes, 3).map_err(engine_failure)?;
        let attributes = attributes.ok_or(VideoFailure::Decode)?;
        // SAFETY: the keys are constants and `notify` is a live interface the store takes its own reference of.
        unsafe { attributes.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, notify) }.map_err(engine_failure)?;
        // SAFETY: as above, with the live device manager.
        unsafe { attributes.SetUnknown(&MF_MEDIA_ENGINE_DXGI_MANAGER, &manager) }.map_err(engine_failure)?;
        // SAFETY: a constant key and a number.
        unsafe {
            attributes.SetUINT32(
                &MF_MEDIA_ENGINE_VIDEO_OUTPUT_FORMAT,
                DXGI_FORMAT_B8G8R8A8_UNORM.0 as u32,
            )
        }
        .map_err(engine_failure)?;

        // SAFETY: COM is initialized on this thread; the class id is a constant.
        let factory: IMFMediaEngineClassFactory =
            unsafe { CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER) }
                .map_err(engine_failure)?;
        // SAFETY: the factory and the attribute store are live.
        let engine = unsafe { factory.CreateInstance(0, &attributes) }.map_err(engine_failure)?;
        let engine: IMFMediaEngineEx = engine.cast().map_err(engine_failure)?;
        let engine = Self {
            engine,
            stream: ComStream::from_file(file),
            _manager: manager,
            surfaces: None,
            context,
            device,
        };
        engine.load(path)?;
        Ok(engine)
    }

    fn load(&self, path: &str) -> Result<(), VideoFailure> {
        let bytes = mfplat::create_byte_stream_on_stream(&self.stream.istream()).map_err(engine_failure)?;
        // The name only hints at the container; the real one may hold `#` or `%`, which a URL reads differently.
        let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("mp4");
        let url = BSTR::from(format!("video.{extension}").as_str());
        // SAFETY: a live engine, a live byte stream and a string that outlives the call.
        unsafe { self.engine.SetSourceFromByteStream(&bytes, &url) }.map_err(engine_failure)
    }

    fn stream_number(&self, stream: u32, key: &windows::core::GUID) -> Option<u64> {
        // SAFETY: a live engine and a constant key; the value is returned owned.
        let value = unsafe { self.engine.GetStreamAttribute(stream, key) }.ok()?;
        u64::try_from(&value).ok()
    }

    fn surfaces(&mut self, size: (u32, u32)) -> windows::core::Result<(ID3D11Texture2D, ID3D11Texture2D)> {
        if let Some(surfaces) = self.surfaces.as_ref().filter(|surfaces| surfaces.size == size) {
            return Ok((surfaces.target.clone(), surfaces.staging.clone()));
        }
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut target = None;
        // SAFETY: the description and the out slot are locals that outlive the call; no initial data.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut target)) }?;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut staging = None;
        // SAFETY: as above.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut staging)) }?;
        let (Some(target), Some(staging)) = (target, staging) else {
            return Err(windows::Win32::Foundation::E_FAIL.into());
        };
        self.surfaces = Some(Surfaces {
            size,
            target: target.clone(),
            staging: staging.clone(),
        });
        Ok((target, staging))
    }

    fn draw(&mut self, size: (u32, u32), turns: u8, pixels: &mut [u8]) -> windows::core::Result<()> {
        let (target, staging) = self.surfaces(size)?;
        // `size` is at most `MAX_SIDE` on each side.
        let area = RECT {
            left: 0,
            top: 0,
            right: size.0 as i32,
            bottom: size.1 as i32,
        };
        let border = MFARGB {
            rgbBlue: 0,
            rgbGreen: 0,
            rgbRed: 0,
            rgbAlpha: 255,
        };
        // SAFETY: the texture belongs to the engine's device; the rectangle and the colour outlive the call.
        unsafe { self.engine.TransferVideoFrame(&target, None, &area, Some(&border)) }?;
        // SAFETY: two textures of one device with the same size and format.
        unsafe { self.context.CopyResource(&staging, &target) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: `staging` is CPU readable and `mapped` outlives the call.
        unsafe { self.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }?;
        let (width, height) = (size.0 as usize, size.1 as usize);
        let pitch = mapped.RowPitch as usize;
        if !mapped.pData.is_null() && pitch >= width * 4 && height > 0 {
            // SAFETY: a mapped texture has `height` rows `pitch` bytes apart, readable until `Unmap`; the slice ends at
            // the last pixel of the last row.
            let source =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * (height - 1) + width * 4) };
            copy_turned(source, pitch, (width, height), turns, pixels);
        }
        // SAFETY: unmaps what was mapped above; `source` is not used after this.
        unsafe { self.context.Unmap(&staging, 0) };
        Ok(())
    }
}

impl Engine for MfEngine {
    fn play(&mut self) {
        // SAFETY: a live engine; no arguments. A refusal comes back as an error event.
        let _ = unsafe { self.engine.Play() };
    }

    fn pause(&mut self) {
        // SAFETY: a live engine; no arguments.
        let _ = unsafe { self.engine.Pause() };
    }

    fn seek(&mut self, time: Duration) {
        // SAFETY: a live engine; a number.
        let _ = unsafe { self.engine.SetCurrentTime(time.as_secs_f64()) };
    }

    fn seeking(&self) -> bool {
        // SAFETY: a live engine; returns a flag.
        unsafe { self.engine.IsSeeking() }.as_bool()
    }

    fn set_muted(&mut self, muted: bool) {
        // SAFETY: a live engine; a flag.
        let _ = unsafe { self.engine.SetMuted(muted) };
    }

    fn position(&self) -> Duration {
        // SAFETY: a live engine; returns a number.
        let seconds = unsafe { self.engine.GetCurrentTime() };
        Duration::try_from_secs_f64(seconds).unwrap_or_default()
    }

    fn metadata(&mut self) -> Metadata {
        let (mut width, mut height) = (0, 0);
        // SAFETY: a live engine and two out locals.
        let _ = unsafe { self.engine.GetNativeVideoSize(Some(&mut width), Some(&mut height)) };
        let native = (width, height);
        let mut stored = None;
        let mut rotation = 0;
        let mut has_sound_stream = false;
        // SAFETY: a live engine; returns a number.
        let streams = unsafe { self.engine.GetNumberOfStreams() }.unwrap_or(0);
        for stream in 0..streams {
            if stored.is_none()
                && let Some(packed) = self.stream_number(stream, &MF_MT_FRAME_SIZE)
            {
                // Width in the high half, height in the low one.
                stored = Some(((packed >> 32) as u32, packed as u32));
                let angle = self.stream_number(stream, &MF_MT_VIDEO_ROTATION).unwrap_or(0);
                rotation = clockwise(u32::try_from(angle).unwrap_or(0));
            }
            has_sound_stream |= self.stream_number(stream, &MF_MT_AUDIO_NUM_CHANNELS).is_some();
        }
        let stored = stored.unwrap_or(native);
        let turns = turns_left(rotation, stored, native);
        // SAFETY: a live engine; each returns a plain value.
        let (duration, has_video, has_audio) = unsafe {
            (
                self.engine.GetDuration(),
                self.engine.HasVideo().as_bool(),
                self.engine.HasAudio().as_bool(),
            )
        };
        Metadata {
            info: VideoInfo {
                duration: Duration::try_from_secs_f64(duration).unwrap_or_default(),
                width: stored.0,
                height: stored.1,
                rotation,
                ..VideoInfo::default()
            },
            has_video,
            audio_missing: has_sound_stream && !has_audio,
            display: turned(native, turns),
            turns,
        }
    }

    fn tick(&mut self) -> Option<i64> {
        // SAFETY: a live engine; returns a number.
        unsafe { self.engine.OnVideoStreamTick() }.ok()
    }

    fn frame(&mut self, size: (u32, u32), turns: u8, pixels: &mut [u8]) -> Result<(), FrameError> {
        self.draw(size, turns, pixels).map_err(|error| {
            // SAFETY: a live device; returns its state.
            let removed = unsafe { self.device.GetDeviceRemovedReason() }.is_err();
            if removed || is_device_lost(error.code()) {
                FrameError::DeviceLost
            } else {
                FrameError::Other
            }
        })
    }
}

impl Drop for MfEngine {
    fn drop(&mut self) {
        // SAFETY: a live engine that is not used after this; the fields are released next.
        let _ = unsafe { self.engine.Shutdown() };
    }
}

fn run<B: Backend>(core: &mut Core<B>, messages: &Receiver<Msg>) {
    loop {
        let message = match core.wait() {
            Some(limit) => match messages.recv_timeout(limit) {
                Ok(message) => Some(message),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match messages.recv() {
                Ok(message) => Some(message),
                Err(_) => break,
            },
        };
        if matches!(message, Some(Msg::Quit)) {
            break;
        }
        let closing = matches!(message, Some(Msg::Command(Command::Close)));
        let step = catch_unwind(AssertUnwindSafe(|| {
            if let Some(message) = message {
                core.handle(message);
            }
            core.pump(Instant::now());
        }));
        if step.is_err() {
            if closing {
                core.release();
                core.released();
            } else {
                core.fail(VideoFailure::Decode);
            }
        }
    }
}

struct Worker {
    messages: Sender<Msg>,
    /// Disconnects when the thread ends.
    done: Receiver<()>,
    thread: JoinHandle<()>,
}

impl Worker {
    fn spawn(sink: PlayerEventSink, slot: Arc<FrameSlot>) -> std::io::Result<Self> {
        let (messages, inbox) = mpsc::channel();
        let (finished, done) = mpsc::channel::<()>();
        let from_engine = messages.clone();
        let thread = thread::Builder::new().name("video-player".to_owned()).spawn(move || {
            let _finished = finished;
            // Declared first: everything of the core is released before Media Foundation is shut down.
            let platform = Platform::start();
            let backend = MfBackend {
                messages: from_engine,
                platform_ready: platform.media_foundation,
            };
            let mut core = Core::new(backend, sink, slot);
            run(&mut core, &inbox);
        })?;
        Ok(Self { messages, done, thread })
    }

    fn send(&self, command: Command) -> bool {
        self.messages.send(Msg::Command(command)).is_ok()
    }
}

/// The video player of the app. Its thread is made at the first [`open`](VideoPlayer::open).
pub struct MediaEnginePlayer {
    sink: PlayerEventSink,
    slot: Arc<FrameSlot>,
    worker: Option<Worker>,
    generation: u64,
    muted: bool,
    target: (u32, u32),
}

impl MediaEnginePlayer {
    #[must_use]
    pub fn new(sink: PlayerEventSink, slot: Arc<FrameSlot>) -> Self {
        Self {
            sink,
            slot,
            worker: None,
            generation: 0,
            muted: false,
            target: (0, 0),
        }
    }

    fn send(&self, command: Command) {
        if let Some(worker) = &self.worker {
            worker.send(command);
        }
    }
}

impl fmt::Debug for MediaEnginePlayer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaEnginePlayer")
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl VideoPlayer for MediaEnginePlayer {
    fn pause_handle(&self) -> Option<PauseHandle> {
        let messages = self.worker.as_ref()?.messages.clone();
        Some(Arc::new(move || {
            // A thread that ended plays nothing.
            let _ = messages.send(Msg::Command(Command::Pause));
        }))
    }

    fn open(&mut self, path: &str, generation: u64) {
        self.generation = generation;
        if self.worker.is_none() {
            match Worker::spawn(Arc::clone(&self.sink), Arc::clone(&self.slot)) {
                Ok(worker) => {
                    worker.send(Command::Muted(self.muted));
                    worker.send(Command::TargetSize(self.target.0, self.target.1));
                    self.worker = Some(worker);
                }
                Err(_) => {
                    (self.sink)(PlayerEvent::Failed {
                        generation,
                        failure: VideoFailure::NoDevice,
                    });
                    return;
                }
            }
        }
        self.send(Command::Open(path.to_owned(), generation));
    }

    fn play(&mut self) {
        self.send(Command::Play);
    }

    fn pause(&mut self) {
        self.send(Command::Pause);
    }

    fn seek(&mut self, time: Duration) {
        self.send(Command::Seek(time));
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.send(Command::Muted(muted));
    }

    fn set_target_size(&mut self, width: u32, height: u32) {
        self.target = (width, height);
        self.send(Command::TargetSize(width, height));
    }

    fn close(&mut self) {
        // Without a thread (nothing was opened, or it ended) no file is held.
        if !self.worker.as_ref().is_some_and(|worker| worker.send(Command::Close)) {
            (self.sink)(PlayerEvent::Released {
                generation: self.generation,
            });
        }
    }
}

impl Drop for MediaEnginePlayer {
    fn drop(&mut self) {
        let Some(worker) = self.worker.take() else {
            return;
        };
        let _ = worker.messages.send(Msg::Quit);
        // A thread stuck in a driver is left behind rather than waited for.
        if worker.done.recv_timeout(JOIN_LIMIT) != Err(RecvTimeoutError::Timeout) {
            let _ = worker.thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::{Mutex, PoisonError};

    use pr_test_support::TempRoot;

    use super::*;

    /// What the fake engine and the event sink saw, in order.
    #[derive(Debug, Clone, PartialEq)]
    enum Seen {
        Created(u64),
        Dropped(u64),
        Play,
        Seek(Duration),
        Drawn((u32, u32), u8),
        Event(PlayerEvent),
    }

    #[derive(Default)]
    struct Fake {
        seen: Vec<Seen>,
        pts: i64,
        position: Duration,
        lose_device: bool,
        seeking: bool,
        ticks: u32,
    }

    type Shared = Arc<Mutex<Fake>>;

    fn lock(fake: &Shared) -> std::sync::MutexGuard<'_, Fake> {
        fake.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct FakeEngine {
        fake: Shared,
        epoch: u64,
    }

    impl Drop for FakeEngine {
        fn drop(&mut self) {
            lock(&self.fake).seen.push(Seen::Dropped(self.epoch));
        }
    }

    impl Engine for FakeEngine {
        fn play(&mut self) {
            lock(&self.fake).seen.push(Seen::Play);
        }
        fn pause(&mut self) {}
        fn seek(&mut self, time: Duration) {
            lock(&self.fake).seen.push(Seen::Seek(time));
        }
        fn seeking(&self) -> bool {
            lock(&self.fake).seeking
        }
        fn set_muted(&mut self, _muted: bool) {}
        fn position(&self) -> Duration {
            lock(&self.fake).position
        }
        fn metadata(&mut self) -> Metadata {
            Metadata {
                info: VideoInfo::default(),
                has_video: true,
                audio_missing: true,
                display: (4, 2),
                turns: 1,
            }
        }
        fn tick(&mut self) -> Option<i64> {
            let mut fake = lock(&self.fake);
            fake.ticks += 1;
            Some(fake.pts)
        }
        fn frame(&mut self, size: (u32, u32), turns: u8, pixels: &mut [u8]) -> Result<(), FrameError> {
            let mut fake = lock(&self.fake);
            if fake.lose_device {
                return Err(FrameError::DeviceLost);
            }
            assert_eq!(pixels.len(), size.0 as usize * size.1 as usize * 4);
            fake.seen.push(Seen::Drawn(size, turns));
            Ok(())
        }
    }

    struct FakeBackend(Shared);

    impl Backend for FakeBackend {
        type Engine = FakeEngine;
        fn create(&mut self, path: &str, epoch: u64) -> Result<FakeEngine, VideoFailure> {
            if path == "missing" {
                return Err(VideoFailure::Io);
            }
            lock(&self.0).seen.push(Seen::Created(epoch));
            Ok(FakeEngine {
                fake: Arc::clone(&self.0),
                epoch,
            })
        }
    }

    fn core() -> (Core<FakeBackend>, Shared) {
        let fake = Shared::default();
        let events = Arc::clone(&fake);
        let sink: PlayerEventSink = Arc::new(move |event| lock(&events).seen.push(Seen::Event(event)));
        let core = Core::new(FakeBackend(Arc::clone(&fake)), sink, Arc::new(FrameSlot::new()));
        (core, fake)
    }

    fn take(fake: &Shared) -> Vec<Seen> {
        std::mem::take(&mut lock(fake).seen)
    }

    fn send(core: &mut Core<FakeBackend>, command: Command) {
        core.handle(Msg::Command(command));
    }

    fn signal(core: &mut Core<FakeBackend>, signal: Signal) {
        let epoch = core.epoch;
        core.handle(Msg::Signal { epoch, signal });
    }

    fn loaded() -> (Core<FakeBackend>, Shared) {
        let (mut core, fake) = core();
        send(&mut core, Command::Open("a".to_owned(), 7));
        signal(&mut core, Signal::Metadata);
        signal(&mut core, Signal::FirstFrame);
        core.pump(Instant::now());
        take(&fake);
        (core, fake)
    }

    fn drawn(seen: &[Seen]) -> usize {
        seen.iter().filter(|s| matches!(s, Seen::Drawn(..))).count()
    }

    fn position(generation: u64) -> Seen {
        Seen::Event(PlayerEvent::Position {
            generation,
            time: Duration::ZERO,
        })
    }

    #[test]
    fn open_reports_ready_then_missing_sound_then_the_first_picture() {
        let (mut core, fake) = core();
        send(&mut core, Command::Open("a".to_owned(), 7));
        core.pump(Instant::now());
        assert_eq!(take(&fake), [Seen::Created(1)]);
        assert_eq!(core.wait(), None);

        signal(&mut core, Signal::Metadata);
        signal(&mut core, Signal::FirstFrame);
        assert_eq!(core.wait(), Some(POLL));
        core.pump(Instant::now());

        assert_eq!(
            take(&fake),
            [
                Seen::Event(PlayerEvent::Ready {
                    generation: 7,
                    info: VideoInfo::default()
                }),
                Seen::Event(PlayerEvent::Failed {
                    generation: 7,
                    failure: VideoFailure::NoAudio
                }),
                // Shown 4x2, stored 2x4.
                Seen::Drawn((2, 4), 1),
                position(7),
            ]
        );
        let (_, frame) = core.slot.peek().expect("a picture");
        assert_eq!((frame.width, frame.height, frame.generation), (4, 2, 7));
        assert_eq!(core.wait(), None);
    }

    #[test]
    fn paused_video_draws_again_only_for_a_seek_or_a_new_size() {
        let (mut core, fake) = loaded();
        core.pump(Instant::now());
        assert!(take(&fake).is_empty());

        send(&mut core, Command::TargetSize(2, 2));
        core.pump(Instant::now());
        assert_eq!(take(&fake), [Seen::Drawn((1, 2), 1), position(7)]);
        send(&mut core, Command::TargetSize(2, 2));
        core.pump(Instant::now());
        assert!(take(&fake).is_empty());

        send(&mut core, Command::Seek(Duration::from_secs(1)));
        core.pump(Instant::now());
        assert_eq!(take(&fake), [Seen::Seek(Duration::from_secs(1))]);
        signal(&mut core, Signal::Seeked);
        core.pump(Instant::now());
        assert_eq!(drawn(&take(&fake)), 1);
    }

    #[test]
    fn paused_video_asks_for_pictures_only_while_a_seek_is_unfinished() {
        let (mut core, fake) = loaded();
        lock(&fake).ticks = 0;
        send(&mut core, Command::Seek(Duration::from_secs(1)));
        lock(&fake).seeking = true;
        assert_eq!(core.wait(), Some(POLL));
        core.pump(Instant::now());
        assert_eq!(lock(&fake).ticks, 1);
        assert_eq!(drawn(&take(&fake)), 0);

        lock(&fake).seeking = false;
        assert_eq!(core.wait(), None);
        core.pump(Instant::now());
        assert_eq!(lock(&fake).ticks, 1);
    }

    #[test]
    fn playing_draws_each_new_picture_once_and_reports_the_time_between() {
        let (mut core, fake) = loaded();
        send(&mut core, Command::Play);
        let start = Instant::now();
        lock(&fake).pts = 10;
        core.pump(start);
        assert_eq!(drawn(&take(&fake)), 1);

        core.pump(start + Duration::from_millis(100));
        assert!(take(&fake).is_empty());
        core.pump(start + REPORT);
        assert_eq!(take(&fake), [position(7)]);

        lock(&fake).pts = 20;
        core.pump(start + REPORT);
        assert_eq!(drawn(&take(&fake)), 1);

        signal(&mut core, Signal::Ended);
        assert_eq!(
            take(&fake),
            [position(7), Seen::Event(PlayerEvent::Ended { generation: 7 })]
        );
        assert_eq!(core.wait(), None);
    }

    #[test]
    fn playing_draws_nothing_while_the_engine_has_no_picture() {
        let (mut core, fake) = core();
        send(&mut core, Command::Open("a".to_owned(), 7));
        send(&mut core, Command::Play);
        signal(&mut core, Signal::Metadata);
        core.pump(Instant::now());
        assert_eq!(drawn(&take(&fake)), 0);

        // The same after a seek, which forgets the last time stamp.
        lock(&fake).pts = 10;
        core.pump(Instant::now());
        assert_eq!(drawn(&take(&fake)), 1);
        send(&mut core, Command::Seek(Duration::from_secs(1)));
        lock(&fake).pts = 0;
        core.pump(Instant::now());
        assert_eq!(drawn(&take(&fake)), 0);
    }

    #[test]
    fn signals_of_a_replaced_engine_are_ignored() {
        let (mut core, fake) = loaded();
        send(&mut core, Command::Open("b".to_owned(), 8));
        assert_eq!(take(&fake), [Seen::Dropped(1), Seen::Created(2)]);
        assert!(core.slot.peek().is_none());

        core.handle(Msg::Signal {
            epoch: 1,
            signal: Signal::Ended,
        });
        assert!(take(&fake).is_empty());
    }

    #[test]
    fn close_lets_the_engine_go_before_released_and_always_answers() {
        let released = |generation| Seen::Event(PlayerEvent::Released { generation });
        let (mut core, fake) = loaded();
        send(&mut core, Command::Close);
        assert_eq!(take(&fake), [Seen::Dropped(1), released(7)]);
        assert!(core.slot.peek().is_none());
        send(&mut core, Command::Close);
        assert_eq!(take(&fake), [released(7)]);

        send(&mut core, Command::Open("missing".to_owned(), 9));
        send(&mut core, Command::Close);
        assert_eq!(
            take(&fake),
            [
                Seen::Event(PlayerEvent::Failed {
                    generation: 9,
                    failure: VideoFailure::Io
                }),
                released(9)
            ]
        );
    }

    #[test]
    fn player_without_a_thread_answers_close() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let events = Arc::clone(&seen);
        let sink: PlayerEventSink = Arc::new(move |event| {
            events.lock().unwrap_or_else(PoisonError::into_inner).push(event);
        });
        let mut player = MediaEnginePlayer::new(sink, Arc::new(FrameSlot::new()));
        player.play();
        player.close();
        assert_eq!(
            *seen.lock().unwrap_or_else(PoisonError::into_inner),
            [PlayerEvent::Released { generation: 0 }]
        );
    }

    #[test]
    fn lost_device_rebuilds_once_at_the_same_time_then_fails() {
        let (mut core, fake) = loaded();
        send(&mut core, Command::Play);
        take(&fake);
        {
            let mut state = lock(&fake);
            state.position = Duration::from_secs(3);
            state.lose_device = true;
            state.pts = 10;
        }
        core.pump(Instant::now());
        assert_eq!(take(&fake), [Seen::Dropped(1), Seen::Created(2)]);

        lock(&fake).lose_device = false;
        signal(&mut core, Signal::Metadata);
        // No second `Ready`.
        assert_eq!(take(&fake), [Seen::Seek(Duration::from_secs(3)), Seen::Play]);

        signal(
            &mut core,
            Signal::Error {
                code: 3,
                hr: HRESULT(DXGI_ERROR_DEVICE_REMOVED_HRESULT),
            },
        );
        assert_eq!(
            take(&fake),
            [
                Seen::Dropped(2),
                Seen::Event(PlayerEvent::Failed {
                    generation: 7,
                    failure: VideoFailure::NoDevice
                })
            ]
        );
    }

    #[test]
    fn engine_errors_map_to_failures() {
        let ok = HRESULT(0);
        assert_eq!(failure_of(4, ok), VideoFailure::Unsupported);
        assert_eq!(failure_of(5, ok), VideoFailure::Unsupported);
        assert_eq!(failure_of(3, ok), VideoFailure::Decode);
        assert_eq!(failure_of(2, ok), VideoFailure::Io);
        assert_eq!(failure_of(3, MF_E_TOPO_CODEC_NOT_FOUND), VideoFailure::Unsupported);
        assert_eq!(failure_of(4, FILE_ERRORS[2]), VideoFailure::Io);
        assert_eq!(failure_of(0, DXGI_ERROR_UNSUPPORTED), VideoFailure::NoDevice);
        assert_eq!(
            failure_of(3, HRESULT(DXGI_ERROR_DEVICE_RESET_HRESULT)),
            VideoFailure::NoDevice
        );
    }

    #[test]
    fn pool_reuses_a_buffer_only_when_nothing_else_holds_it() {
        let mut pool = FramePool::default();
        let mut fill = || pool.fill::<()>(8, |_| Ok(())).expect("filled");
        let first = fill();
        let second = fill();
        assert!(!Arc::ptr_eq(&first, &second));
        let address = first.as_ptr();
        drop(first);
        let third = fill();
        assert_eq!(third.as_ptr(), address);
        let held: Vec<_> = (0..10).map(|_| fill()).collect();
        assert_eq!(held.len(), 10);
        assert_eq!(pool.buffers.len(), POOL_SIZE);
    }

    #[test]
    fn picture_size_fits_the_target_and_the_limit() {
        assert_eq!(frame_size((3840, 2160), (0, 0)), (2560, 1440));
        assert_eq!(frame_size((3840, 2160), (960, 960)), (960, 540));
        assert_eq!(frame_size((640, 480), (1920, 1080)), (640, 480));
        assert_eq!(frame_size((1080, 1920), (0, 0)), (1080, 1920));
        assert_eq!(frame_size((0, 5), (9, 9)), (0, 0));
    }

    #[test]
    fn rotation_is_left_to_the_copy_unless_the_engine_turned_the_picture() {
        assert_eq!(turns_left(0, (4, 2), (4, 2)), 0);
        assert_eq!(turns_left(90, (4, 2), (4, 2)), 1);
        assert_eq!(turns_left(270, (4, 2), (4, 2)), 3);
        assert_eq!(turns_left(90, (4, 2), (2, 4)), 0);
        assert_eq!(turns_left(90, (3, 3), (3, 3)), 1);
        assert_eq!(turns_left(180, (4, 2), (4, 2)), 2);
        assert_eq!([0, 90, 180, 270].map(clockwise), [0, 270, 180, 90]);
    }

    #[test]
    fn copy_drops_the_padding_and_turns_clockwise() {
        // 2x3 pixels numbered in reading order, with 4 bytes of padding per row.
        let mut source = vec![0u8; 36];
        for (number, at) in [0, 4, 12, 16, 24, 28].into_iter().enumerate() {
            source[at] = number as u8;
        }
        let copy = |turns| {
            let mut pixels = vec![0u8; 24];
            copy_turned(&source, 12, (2, 3), turns, &mut pixels);
            assert!(pixels.chunks_exact(4).all(|pixel| pixel[3] == 255));
            pixels.chunks_exact(4).map(|pixel| pixel[0]).collect::<Vec<_>>()
        };
        assert_eq!(copy(0), [0, 1, 2, 3, 4, 5]);
        assert_eq!(copy(1), [4, 2, 0, 5, 3, 1]);
        assert_eq!(copy(2), [5, 4, 3, 2, 1, 0]);
        assert_eq!(copy(3), [1, 3, 5, 0, 2, 4]);
    }

    /// An uncompressed RGB32 AVI of `frames` grey pictures at 10 per second.
    fn write_avi(path: &Path, width: u32, height: u32, frames: u32) -> std::io::Result<()> {
        fn words(values: &[u32]) -> Vec<u8> {
            values.iter().flat_map(|value| value.to_le_bytes()).collect()
        }
        fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = id.to_vec();
            out.extend((body.len() as u32).to_le_bytes());
            out.extend(body);
            out
        }
        fn list(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            chunk(b"LIST", &[kind.as_slice(), body].concat())
        }

        let size = width * height * 4;
        // Main header: microseconds per frame, rate, padding, "has index", frames, initial, streams, buffer, size.
        let avih = words(&[
            100_000,
            size * 10,
            0,
            0x10,
            frames,
            0,
            1,
            size,
            width,
            height,
            0,
            0,
            0,
            0,
        ]);
        let mut strh = b"vidsDIB ".to_vec();
        // Flags, priority and language, initial frames, scale, rate, start, length, buffer, quality, sample size.
        strh.extend(words(&[0, 0, 0, 1, 10, 0, frames, size, u32::MAX, 0]));
        strh.extend(
            [0u16, 0, width as u16, height as u16]
                .iter()
                .flat_map(|v| v.to_le_bytes()),
        );
        // BITMAPINFOHEADER: size, width, height, one plane of 32 bits, no compression.
        let strf = words(&[40, width, height, 1 | (32 << 16), 0, size, 0, 0, 0, 0]);
        let stream = list(b"strl", &[chunk(b"strh", &strh), chunk(b"strf", &strf)].concat());
        let header = list(b"hdrl", &[chunk(b"avih", &avih), stream].concat());

        let picture = chunk(b"00db", &vec![128; size as usize]);
        let movie = list(b"movi", &picture.repeat(frames as usize));
        let mut index = Vec::new();
        for frame in 0..frames {
            index.extend(b"00db");
            index.extend(words(&[0x10, 4 + frame * (size + 8), size]));
        }
        let body = [b"AVI ".to_vec(), header, movie, chunk(b"idx1", &index)].concat();
        File::create(path)?.write_all(&chunk(b"RIFF", &body))
    }

    #[test]
    #[ignore = "native: Media Foundation"]
    fn a_clip_opens_seeks_closes_and_can_be_deleted() {
        let root = TempRoot::new("video-player");
        let path = root.join("clip # 100%.avi");
        write_avi(&path, 64, 48, 20).expect("clip");
        let (events, inbox) = mpsc::channel();
        let events = Mutex::new(events);
        let sink: PlayerEventSink = Arc::new(move |event| {
            let _ = events.lock().unwrap_or_else(PoisonError::into_inner).send(event);
        });
        let slot = Arc::new(FrameSlot::new());
        let mut player = MediaEnginePlayer::new(sink, Arc::clone(&slot));
        let wait_for = |wanted: fn(&PlayerEvent) -> bool| loop {
            let event = inbox.recv_timeout(Duration::from_secs(30)).expect("an event");
            assert!(!matches!(event, PlayerEvent::Failed { .. }), "{event:?}");
            if wanted(&event) {
                break event;
            }
        };

        player.open(path.to_str().expect("a UTF-8 temp path"), 1);
        wait_for(|event| matches!(event, PlayerEvent::Position { .. }));
        let (first, frame) = slot.peek().expect("a picture");
        assert_eq!((frame.width, frame.height), (64, 48));

        player.seek(Duration::from_secs(1));
        wait_for(|event| matches!(event, PlayerEvent::Position { .. }));
        assert!(slot.peek().is_some_and(|(sequence, _)| sequence > first));

        player.close();
        wait_for(|event| matches!(event, PlayerEvent::Released { .. }));
        // Deleting succeeds beside the player's own handle, which shares delete; an open that shares nothing does not.
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("no handle is left on the clip");
        std::fs::remove_file(&path).expect("the player let the file go");
    }
}
