//! Rust-only (no C# counterpart): playback state of the video on screen.
//!
//! Every decision is made here, from calls of the view model and events of the player; nothing waits. Times are given
//! by the caller as the time elapsed since a fixed origin of its own.

use std::time::Duration;

use pr_core::text::eq_ignore_case;

use super::{PauseHandle, PlayerEvent, VideoFailure, VideoInfo, VideoPlayer};

/// How far one skip key goes.
pub const SKIP_STEP: Duration = Duration::from_secs(5);

/// How long a file action waits for the player to let a file go.
pub const RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// How far from its target a seek may report and still count as landed.
const SEEK_SLACK: Duration = Duration::from_secs(1);

/// The player does not say when a seek is done, so times away from the target are taken as sent before it. After this
/// many the seek is taken to have landed elsewhere.
const STALE_LIMIT: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Opening,
    Paused,
    Playing,
    Ended,
    Failed(VideoFailure),
    /// The video was closed and the player still holds its file.
    Releasing,
}

/// Why playback is paused from outside the controls. Nothing resumes by itself afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PauseReason {
    Minimized,
    Dialog,
    Slideshow,
}

/// Names one wait of [`VideoController::release`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReleaseTicket(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseState {
    /// Nothing holds the file.
    Ready,
    Waiting(ReleaseTicket),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReleaseEnd {
    Released,
    /// The player did not answer in time: the file action may still be tried and reports its own failure.
    TimedOut,
}

/// A file the player holds, by the generation of its open.
#[derive(Debug)]
struct Held {
    generation: u64,
    path: String,
}

#[derive(Debug)]
struct Wait {
    ticket: ReleaseTicket,
    path: String,
    generations: Vec<u64>,
    deadline: Duration,
}

/// Drives one [`VideoPlayer`] for the whole session.
#[derive(Debug)]
pub struct VideoController {
    player: Box<dyn VideoPlayer>,
    state: PlaybackState,
    generation: u64,
    open: Option<Held>,
    /// Closed, and no [`PlayerEvent::Released`] yet.
    closing: Vec<Held>,
    waits: Vec<Wait>,
    last_ticket: u64,
    muted: bool,
    info: Option<VideoInfo>,
    position: Duration,
    no_audio: bool,
    dragging: bool,
    play_after_drag: bool,
    /// Where the seek in flight goes.
    seek_target: Option<Duration>,
    /// The times passed over since that seek was sent.
    stale: u32,
    /// The newest position asked for while a seek was in flight.
    wanted: Option<Duration>,
}

impl VideoController {
    pub fn new(player: Box<dyn VideoPlayer>) -> Self {
        Self {
            player,
            state: PlaybackState::Idle,
            generation: 0,
            open: None,
            closing: Vec::new(),
            waits: Vec::new(),
            last_ticket: 0,
            muted: false,
            info: None,
            position: Duration::ZERO,
            no_audio: false,
            dragging: false,
            play_after_drag: false,
            seek_target: None,
            stale: 0,
            wanted: None,
        }
    }

    pub fn state(&self) -> PlaybackState {
        self.state
    }

    /// The video on screen; `None` once it was closed.
    pub fn path(&self) -> Option<&str> {
        self.open.as_ref().map(|held| held.path.as_str())
    }

    /// The generation of the newest [`open`](Self::open); the pictures of the video on screen carry it.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Every file the player may still hold: the video on screen and those closed and not let go yet.
    pub fn held_paths(&self) -> Vec<String> {
        self.open
            .iter()
            .chain(&self.closing)
            .map(|held| held.path.clone())
            .collect()
    }

    /// Known from [`PlayerEvent::Ready`] on.
    pub fn info(&self) -> Option<&VideoInfo> {
        self.info.as_ref()
    }

    /// Zero while not known.
    pub fn duration(&self) -> Duration {
        self.info.as_ref().map_or(Duration::ZERO, |info| info.duration)
    }

    /// While a seek is under way, where it goes.
    pub fn position(&self) -> Duration {
        self.position
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    /// The sound of this video cannot be played.
    pub fn no_audio(&self) -> bool {
        self.no_audio
    }

    pub fn dragging(&self) -> bool {
        self.dragging
    }

    /// The display should stay on.
    pub fn keep_awake_wanted(&self) -> bool {
        self.state == PlaybackState::Playing
    }

    /// Opens `path`, paused, in place of whatever was open.
    pub fn open(&mut self, path: &str) {
        self.close_current();
        self.generation = self.generation.wrapping_add(1);
        // Opened again while a file action waits for it: that wait is for this hold too.
        for wait in &mut self.waits {
            if eq_ignore_case(&wait.path, path) {
                wait.generations.push(self.generation);
            }
        }
        self.open = Some(Held {
            generation: self.generation,
            path: path.to_owned(),
        });
        self.state = PlaybackState::Opening;
        self.player.open(path, self.generation);
        self.player.set_muted(self.muted);
    }

    /// Closes the video: navigation, another view, folder change, window close.
    pub fn stop(&mut self) {
        if self.close_current() {
            self.state = PlaybackState::Releasing;
        } else if matches!(self.state, PlaybackState::Failed(_)) {
            // The player had already let go; the failure leaves with its video.
            self.state = PlaybackState::Idle;
        }
    }

    pub fn play(&mut self) {
        match self.state {
            PlaybackState::Paused => {}
            PlaybackState::Ended => {
                self.position = Duration::ZERO;
                self.wanted = None;
                self.send_seek(Duration::ZERO);
            }
            _ => return,
        }
        self.play_after_drag = false;
        self.player.play();
        self.state = PlaybackState::Playing;
    }

    pub fn pause(&mut self) {
        if self.state == PlaybackState::Playing {
            self.player.pause();
            self.state = PlaybackState::Paused;
        }
    }

    pub fn toggle_play(&mut self) {
        if self.state == PlaybackState::Playing {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn pause_handle(&self) -> Option<PauseHandle> {
        self.player.pause_handle()
    }

    pub fn pause_for(&mut self, _reason: PauseReason) {
        self.pause();
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        if self.open.is_some() {
            self.player.set_muted(muted);
        }
    }

    pub fn toggle_mute(&mut self) {
        self.set_muted(!self.muted);
    }

    pub fn set_target_size(&mut self, width: u32, height: u32) {
        self.player.set_target_size(width, height);
    }

    pub fn skip_back(&mut self) {
        self.seek_to(self.position.saturating_sub(SKIP_STEP));
    }

    pub fn skip_forward(&mut self) {
        self.seek_to(self.position.saturating_add(SKIP_STEP));
    }

    /// Goes to `target`, kept within the video. One seek is in flight at a time: a later target waits for it.
    pub fn seek_to(&mut self, target: Duration) {
        if !self.can_seek() {
            return;
        }
        let duration = self.duration();
        let target = if duration.is_zero() {
            target
        } else {
            target.min(duration)
        };
        if self.state == PlaybackState::Ended {
            if !duration.is_zero() && target >= duration {
                return;
            }
            self.state = PlaybackState::Paused;
        }
        self.position = target;
        if self.seek_target.is_some() {
            self.wanted = Some(target);
        } else {
            self.send_seek(target);
        }
    }

    /// The seek bar was taken. The player holds still until [`end_drag`](Self::end_drag), so that only the seeks of
    /// the drag report positions.
    pub fn begin_drag(&mut self) {
        if self.dragging || !self.can_seek() || self.duration().is_zero() {
            return;
        }
        self.dragging = true;
        self.play_after_drag = self.state == PlaybackState::Playing;
        if self.play_after_drag {
            self.player.pause();
        }
    }

    /// Without a drag under way this does nothing.
    pub fn drag_to(&mut self, target: Duration) {
        if self.dragging {
            self.seek_to(target);
        }
    }

    pub fn end_drag(&mut self) {
        if !self.dragging {
            return;
        }
        self.dragging = false;
        if std::mem::take(&mut self.play_after_drag) && self.state == PlaybackState::Playing {
            if self.position >= self.duration() {
                self.state = PlaybackState::Ended;
            } else {
                self.player.play();
            }
        }
    }

    /// Takes an event of the player; true when the screen may have to be drawn again.
    pub fn handle(&mut self, event: PlayerEvent) -> bool {
        // Released names a video that was already left, so it is matched against every held file.
        if let PlayerEvent::Released { generation } = event {
            return self.released(generation);
        }
        if self.open.as_ref().map(|held| held.generation) != Some(event.generation()) {
            return false;
        }
        match event {
            PlayerEvent::Ready { info, .. } => {
                if self.state != PlaybackState::Opening {
                    return false;
                }
                self.info = Some(info);
                self.state = PlaybackState::Paused;
            }
            PlayerEvent::Position { time, .. } => {
                if let Some(target) = self.seek_target {
                    if time.abs_diff(target) > SEEK_SLACK && self.stale < STALE_LIMIT {
                        self.stale += 1;
                        // Still true: there may be a new picture.
                        return true;
                    }
                    self.seek_target = None;
                }
                if let Some(target) = self.wanted.take() {
                    self.send_seek(target);
                } else if !self.dragging {
                    self.position = time;
                }
            }
            PlayerEvent::Ended { .. } => {
                // During a drag the end of the drag decides.
                if self.dragging || !self.can_seek() {
                    return false;
                }
                let duration = self.duration();
                if !duration.is_zero() {
                    self.position = duration;
                }
                // A seek past the end of a video of unknown length lands here and nowhere else.
                self.seek_target = None;
                self.wanted = None;
                self.state = PlaybackState::Ended;
            }
            PlayerEvent::Failed { failure, .. } => {
                if failure == VideoFailure::NoAudio {
                    self.no_audio = true;
                } else {
                    self.dragging = false;
                    self.play_after_drag = false;
                    self.wanted = None;
                    self.state = PlaybackState::Failed(failure);
                }
            }
            PlayerEvent::Released { .. } => return false,
        }
        true
    }

    /// Asks for the file of `path` before a file action, closing its video when it is the one on screen.
    pub fn release(&mut self, path: &str, now: Duration) -> ReleaseState {
        if self.path().is_some_and(|open| eq_ignore_case(open, path)) {
            self.stop();
        }
        let generations: Vec<u64> = self
            .closing
            .iter()
            .filter(|held| eq_ignore_case(&held.path, path))
            .map(|held| held.generation)
            .collect();
        if generations.is_empty() {
            return ReleaseState::Ready;
        }
        self.last_ticket = self.last_ticket.wrapping_add(1);
        let ticket = ReleaseTicket(self.last_ticket);
        self.waits.push(Wait {
            ticket,
            path: path.to_owned(),
            generations,
            deadline: now.saturating_add(RELEASE_TIMEOUT),
        });
        ReleaseState::Waiting(ticket)
    }

    /// The waits that are over, each reported once. Ask after every event and at [`next_deadline`](Self::next_deadline).
    pub fn take_ended_releases(&mut self, now: Duration) -> Vec<(ReleaseTicket, ReleaseEnd)> {
        let mut ended = Vec::new();
        self.waits.retain(|wait| {
            let end = if wait.generations.is_empty() {
                ReleaseEnd::Released
            } else if now >= wait.deadline {
                ReleaseEnd::TimedOut
            } else {
                return true;
            };
            ended.push((wait.ticket, end));
            false
        });
        ended
    }

    /// When the earliest wait times out.
    pub fn next_deadline(&self) -> Option<Duration> {
        self.waits.iter().map(|wait| wait.deadline).min()
    }

    fn can_seek(&self) -> bool {
        matches!(
            self.state,
            PlaybackState::Paused | PlaybackState::Playing | PlaybackState::Ended
        )
    }

    fn send_seek(&mut self, target: Duration) {
        self.seek_target = Some(target);
        self.stale = 0;
        self.player.seek(target);
    }

    fn released(&mut self, generation: u64) -> bool {
        for wait in &mut self.waits {
            wait.generations.retain(|waited| *waited != generation);
        }
        if self.open.as_ref().is_some_and(|held| held.generation == generation) {
            // The player let go by itself; a failure stays on screen until `stop` or `open`.
            self.open = None;
            self.forget_video();
            if !matches!(self.state, PlaybackState::Failed(_)) {
                self.state = PlaybackState::Idle;
            }
            return true;
        }
        let before = self.closing.len();
        self.closing.retain(|held| held.generation != generation);
        if self.closing.len() == before {
            return false;
        }
        if self.state == PlaybackState::Releasing && generation == self.generation {
            self.state = PlaybackState::Idle;
        }
        true
    }

    /// True when a video was open.
    fn close_current(&mut self) -> bool {
        let Some(held) = self.open.take() else {
            return false;
        };
        self.closing.push(held);
        self.forget_video();
        self.player.close();
        true
    }

    fn forget_video(&mut self) {
        self.info = None;
        self.position = Duration::ZERO;
        self.no_audio = false;
        self.dragging = false;
        self.play_after_drag = false;
        self.seek_target = None;
        self.stale = 0;
        self.wanted = None;
    }
}
