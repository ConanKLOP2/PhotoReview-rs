//! Rust-only (no C# counterpart): the playback controls.
//!
//! A bar at the bottom of the image area and the card shown when a video cannot be played. Lengths are DIP.

use std::time::Duration;

use super::VideoFailure;
use super::controller::PlaybackState;
use crate::input::primitives::{PointD, RectD};
use crate::localization::video_texts;

pub const BAR_HEIGHT: f64 = 40.0;
pub const BUTTON_SIZE: f64 = 32.0;
pub const PADDING: f64 = 8.0;
pub const GAP: f64 = 8.0;
/// The time and then the open button are left out to keep the seek bar at least this wide.
pub const MIN_SEEK_WIDTH: f64 = 96.0;
/// How long the bar stays without mouse movement while the video plays.
pub const HIDE_AFTER: Duration = Duration::from_millis(2500);

/// From left to right: play or pause, seek bar, time, mute, open in another program.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ControlsLayout {
    pub bar: RectD,
    pub play: RectD,
    /// Takes the clicks of the whole bar height; the track is drawn thinner.
    pub seek: RectD,
    pub time: Option<RectD>,
    pub mute: RectD,
    pub open: Option<RectD>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlHit {
    Play,
    Seek,
    Mute,
    Open,
    /// The bar beside its controls: the click must not reach the picture.
    Bar,
}

/// The bar in `area`; `time_width` is the measured width of [`widest_time_text`], so that nothing moves while the
/// video plays.
pub fn layout(area: RectD, time_width: f64) -> ControlsLayout {
    let height = BAR_HEIGHT.min(area.height).max(0.0);
    let bar = RectD {
        x: area.x,
        y: area.bottom() - height,
        width: area.width,
        height,
    };
    let button_height = BUTTON_SIZE.min(height);
    let top = bar.y + (height - button_height) / 2.0;
    let button = |x: f64| RectD {
        x,
        y: top,
        width: BUTTON_SIZE,
        height: button_height,
    };

    // Play, the shortest seek bar and mute.
    let smallest = 2.0 * PADDING + 2.0 * BUTTON_SIZE + 2.0 * GAP + MIN_SEEK_WIDTH;
    let with_open = smallest + GAP + BUTTON_SIZE;
    let shows_open = bar.width >= with_open;
    let shows_time = time_width > 0.0 && bar.width >= with_open + GAP + time_width;

    let play = button(bar.x + PADDING);
    let mut right = bar.right() - PADDING;
    let open = shows_open.then(|| button(right - BUTTON_SIZE));
    if let Some(open) = open {
        right = open.x - GAP;
    }
    let mute = button(right - BUTTON_SIZE);
    right = mute.x - GAP;
    let time = shows_time.then_some(RectD {
        x: right - time_width,
        y: top,
        width: time_width,
        height: button_height,
    });
    if let Some(time) = time {
        right = time.x - GAP;
    }
    let seek_x = play.right() + GAP;
    let seek = RectD {
        x: seek_x,
        y: bar.y,
        width: (right - seek_x).max(0.0),
        height,
    };
    ControlsLayout {
        bar,
        play,
        seek,
        time,
        mute,
        open,
    }
}

impl ControlsLayout {
    pub fn hit(&self, point: PointD) -> Option<ControlHit> {
        if self.play.contains(point) {
            Some(ControlHit::Play)
        } else if self.mute.contains(point) {
            Some(ControlHit::Mute)
        } else if self.open.is_some_and(|open| open.contains(point)) {
            Some(ControlHit::Open)
        } else if self.seek.contains(point) {
            Some(ControlHit::Seek)
        } else {
            self.bar.contains(point).then_some(ControlHit::Bar)
        }
    }

    /// The time the seek bar stands for at `x`, also beside its ends.
    pub fn time_at(&self, x: f64, duration: Duration) -> Duration {
        let fraction = (x - self.seek.x) / self.seek.width;
        if !fraction.is_finite() {
            return Duration::ZERO;
        }
        let fraction = fraction.clamp(0.0, 1.0);
        if fraction >= 1.0 {
            duration
        } else {
            duration.mul_f64(fraction)
        }
    }

    /// Where the seek bar marks `position`; its left end while the duration is not known.
    pub fn thumb_x(&self, position: Duration, duration: Duration) -> f64 {
        if duration.is_zero() {
            return self.seek.x;
        }
        let fraction = (position.as_secs_f64() / duration.as_secs_f64()).min(1.0);
        self.seek.x + self.seek.width * fraction
    }
}

/// `m:ss / m:ss`, or `h:mm:ss` for both from one hour; a duration of zero is not known.
pub fn time_text(position: Duration, duration: Duration) -> String {
    let known = !duration.is_zero();
    let position = if known { position.min(duration) } else { position };
    let hours = position.max(duration).as_secs() >= 3600;
    let clock = |time: Duration| {
        let seconds = time.as_secs();
        if hours {
            format!("{}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
        } else {
            format!("{}:{:02}", seconds / 60, seconds % 60)
        }
    };
    let total = if known { clock(duration) } else { "--:--".to_owned() };
    format!("{} / {total}", clock(position))
}

/// The widest [`time_text`] of a video, with digits of one width. While the duration is not known, room for two
/// digits of minutes.
pub fn widest_time_text(duration: Duration) -> String {
    if duration.is_zero() {
        "00:00 / --:--".to_owned()
    } else {
        time_text(duration, duration)
    }
}

/// Whether the bar is shown; `mouse_moved` is the time of the last mouse movement, on the clock of `now`.
pub fn visible(state: PlaybackState, dragging: bool, now: Duration, mouse_moved: Duration) -> bool {
    match state {
        PlaybackState::Playing => dragging || now.saturating_sub(mouse_moved) < HIDE_AFTER,
        PlaybackState::Opening | PlaybackState::Paused | PlaybackState::Ended => true,
        PlaybackState::Idle | PlaybackState::Failed(_) | PlaybackState::Releasing => false,
    }
}

/// Shown over the poster of a video that cannot be played.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorCard {
    pub message: String,
    pub codec: Option<String>,
    /// Names what to install; plain text, nothing is opened.
    pub hint: Option<String>,
}

/// `codec` is empty when not known.
pub fn error_card(language: &str, file: &str, failure: VideoFailure, codec: &str) -> ErrorCard {
    let extension = if failure == VideoFailure::Unsupported {
        store_extension(codec)
    } else {
        None
    };
    ErrorCard {
        message: video_texts::failed(language, file, failure),
        codec: (!codec.is_empty()).then(|| video_texts::codec_line(language, codec)),
        hint: extension.map(|extension| video_texts::install_hint(language, extension)),
    }
}

/// The Microsoft Store extension that adds the decoder of `codec`.
fn store_extension(codec: &str) -> Option<&'static str> {
    let codec = codec.to_ascii_lowercase();
    let is = |names: &[&str]| names.iter().any(|name| codec.contains(name));
    if is(&["hevc", "h265", "h.265", "hvc1", "hev1"]) {
        Some("HEVC Video Extensions")
    } else if is(&["av1", "av01"]) {
        Some("AV1 Video Extension")
    } else {
        None
    }
}
