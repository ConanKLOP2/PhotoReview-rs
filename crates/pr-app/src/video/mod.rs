//! Rust-only (no C# counterpart): video files in the viewer.
//!
//! The contract between the view model and whatever reads and plays a video. The video file is only ever read.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pr_core::time::DateTimeUtc;

pub mod controller;
pub mod controls;

/// What is known about a video without playing it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VideoInfo {
    /// Zero when the container does not say.
    pub duration: Duration,
    /// Frame size as stored, before [`rotation`](Self::rotation).
    pub width: u32,
    pub height: u32,
    /// Frames per second; zero when not known.
    pub fps: f64,
    /// Empty when not known.
    pub codec: String,
    /// Degrees clockwise to turn a frame for display: 0, 90, 180 or 270.
    pub rotation: u16,
    /// The camera's wall-clock time, zone unknown, as the capture time of a photo is held.
    pub captured_local: Option<DateTimeUtc>,
}

/// Why a video could not be read or played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoFailure {
    /// Windows has no decoder or container reader for it.
    Unsupported,
    Decode,
    /// The sound cannot be played; the picture may still run.
    NoAudio,
    /// No device to draw or decode with.
    NoDevice,
    Io,
}

/// One decoded picture: `width * height` BGRA pixels, rows top down without padding. The player reuses a buffer once
/// nothing else holds it.
#[derive(Clone)]
pub struct VideoFrame {
    pub pixels: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// The [`VideoPlayer::open`] the picture belongs to; zero for a thumbnail.
    pub generation: u64,
}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// The newest frame of the player. Readers look without taking it, so two windows can show the same one.
#[derive(Debug, Default)]
pub struct FrameSlot {
    /// The sequence number of the newest [`put`](Self::put), and its frame unless cleared since.
    newest: Mutex<(u64, Option<VideoFrame>)>,
}

impl FrameSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the frame and returns its sequence number, which is higher than every earlier one.
    pub fn put(&self, frame: VideoFrame) -> u64 {
        let mut newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.0 = newest.0.wrapping_add(1);
        newest.1 = Some(frame);
        newest.0
    }

    /// The newest frame and its sequence number; `None` before the first and after [`clear`](Self::clear).
    pub fn peek(&self) -> Option<(u64, VideoFrame)> {
        let newest = self.newest.lock().unwrap_or_else(PoisonError::into_inner);
        newest.1.as_ref().map(|frame| (newest.0, frame.clone()))
    }

    /// Drops the frame. The numbers go on from where they were.
    pub fn clear(&self) {
        self.newest.lock().unwrap_or_else(PoisonError::into_inner).1 = None;
    }
}

/// Reads what a video is. Blocking: workers only.
pub trait VideoInfoSource: Send + Sync {
    fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure>;
}

/// The picture that stands for a video. Blocking: workers only.
pub trait VideoThumbnailSource: Send + Sync {
    /// Neither side of the result is longer than `max_side`.
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure>;
}

/// What a player reports. `generation` is that of the [`VideoPlayer::open`] it answers: an older one is ignored.
#[derive(Debug, Clone, PartialEq)]
pub enum PlayerEvent {
    Ready {
        generation: u64,
        info: VideoInfo,
    },
    Position {
        generation: u64,
        time: Duration,
    },
    Ended {
        generation: u64,
    },
    Failed {
        generation: u64,
        failure: VideoFailure,
    },
    /// The file is closed: it can be moved, renamed or deleted now.
    Released {
        generation: u64,
    },
}

impl PlayerEvent {
    pub fn generation(&self) -> u64 {
        match self {
            Self::Ready { generation, .. }
            | Self::Position { generation, .. }
            | Self::Ended { generation }
            | Self::Failed { generation, .. }
            | Self::Released { generation } => *generation,
        }
    }
}

/// Where a player sends its events, from whatever thread it runs on. Given to the player when it is made.
pub type PlayerEventSink = Arc<dyn Fn(PlayerEvent) + Send + Sync>;

/// See [`VideoPlayer::pause_handle`].
pub type PauseHandle = Arc<dyn Fn() + Send + Sync>;

/// Plays one video at a time. No call waits for the file or the device; answers come as [`PlayerEvent`]s and pictures
/// through a [`FrameSlot`].
///
/// The slot tells nobody about a new picture, so after every [`FrameSlot::put`] the player sends
/// [`PlayerEvent::Position`] with the generation of that picture, also while paused (the first picture after an open,
/// the one a seek lands on, one drawn again for a new target size). Readers repaint on every `Position`, even one whose
/// time did not change.
pub trait VideoPlayer: fmt::Debug {
    /// Pauses the player from where `&mut self` cannot be had; `None` when there is nothing to pause.
    fn pause_handle(&self) -> Option<PauseHandle> {
        None
    }

    fn open(&mut self, path: &str, generation: u64);
    fn play(&mut self);
    fn pause(&mut self);
    fn seek(&mut self, time: Duration);
    fn set_muted(&mut self, muted: bool);
    /// The size the pictures are shown at, in pixels.
    fn set_target_size(&mut self, width: u32, height: u32);
    /// Lets the file go; [`PlayerEvent::Released`] follows.
    fn close(&mut self);
}

/// Fakes of the contract, for the tests of this crate's users.
pub mod test_support {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::Duration;

    use super::{VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoPlayer, VideoThumbnailSource};

    /// One call a [`FakeVideoPlayer`] received.
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub enum PlayerCall {
        Open(String, u64),
        Play,
        Pause,
        Seek(Duration),
        Muted(bool),
        TargetSize(u32, u32),
        Close,
    }

    /// Records its calls and reports nothing: a test makes the events it needs.
    #[derive(Debug, Default)]
    pub struct FakeVideoPlayer {
        calls: Arc<Mutex<Vec<PlayerCall>>>,
    }

    impl FakeVideoPlayer {
        /// The calls so far and to come; take it before the player is handed over.
        pub fn calls(&self) -> Arc<Mutex<Vec<PlayerCall>>> {
            Arc::clone(&self.calls)
        }

        fn record(&self, call: PlayerCall) {
            self.calls.lock().unwrap_or_else(PoisonError::into_inner).push(call);
        }
    }

    impl VideoPlayer for FakeVideoPlayer {
        fn open(&mut self, path: &str, generation: u64) {
            self.record(PlayerCall::Open(path.to_owned(), generation));
        }

        fn play(&mut self) {
            self.record(PlayerCall::Play);
        }

        fn pause(&mut self) {
            self.record(PlayerCall::Pause);
        }

        fn pause_handle(&self) -> Option<super::PauseHandle> {
            let calls = Arc::clone(&self.calls);
            Some(Arc::new(move || {
                calls
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(PlayerCall::Pause);
            }))
        }

        fn seek(&mut self, time: Duration) {
            self.record(PlayerCall::Seek(time));
        }

        fn set_muted(&mut self, muted: bool) {
            self.record(PlayerCall::Muted(muted));
        }

        fn set_target_size(&mut self, width: u32, height: u32) {
            self.record(PlayerCall::TargetSize(width, height));
        }

        fn close(&mut self) {
            self.record(PlayerCall::Close);
        }
    }

    /// Answers from a table; a path that is not in it cannot be read.
    #[derive(Debug, Default)]
    pub struct FakeVideoSource {
        pub videos: HashMap<String, VideoInfo>,
    }

    impl VideoInfoSource for FakeVideoSource {
        fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure> {
            self.videos.get(path).cloned().ok_or(VideoFailure::Io)
        }
    }

    impl VideoThumbnailSource for FakeVideoSource {
        /// One black pixel.
        fn thumbnail(&self, path: &str, _max_side: u32) -> Result<VideoFrame, VideoFailure> {
            self.info(path)?;
            Ok(VideoFrame {
                pixels: Arc::new(vec![0, 0, 0, 255]),
                width: 1,
                height: 1,
                generation: 0,
            })
        }
    }
}
