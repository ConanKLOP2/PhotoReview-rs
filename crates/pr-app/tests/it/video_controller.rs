//! The playback state machine (`pr_app::video::controller`, Rust-only) over the fake player.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::video::controller::{PauseReason, PlaybackState, ReleaseEnd, ReleaseState, ReleaseTicket, VideoController};
use pr_app::video::test_support::{FakeVideoPlayer, PlayerCall};
use pr_app::video::{PlayerEvent, VideoFailure, VideoInfo};

struct Env {
    video: VideoController,
    calls: Arc<Mutex<Vec<PlayerCall>>>,
}

impl Env {
    fn new() -> Self {
        let player = FakeVideoPlayer::default();
        let calls = player.calls();
        Self {
            video: VideoController::new(Box::new(player)),
            calls,
        }
    }

    /// `a.mp4`, 60 s long, ready and paused; the calls of the open are forgotten.
    fn ready() -> Self {
        let mut env = Self::new();
        env.video.open("a.mp4");
        env.video.handle(ready(1, 60));
        env.take_calls();
        env
    }

    fn take_calls(&self) -> Vec<PlayerCall> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn ready(generation: u64, duration: u64) -> PlayerEvent {
    PlayerEvent::Ready {
        generation,
        info: VideoInfo {
            duration: secs(duration),
            ..VideoInfo::default()
        },
    }
}

fn position(generation: u64, seconds: u64) -> PlayerEvent {
    PlayerEvent::Position {
        generation,
        time: secs(seconds),
    }
}

fn failed(generation: u64, failure: VideoFailure) -> PlayerEvent {
    PlayerEvent::Failed { generation, failure }
}

fn released(generation: u64) -> PlayerEvent {
    PlayerEvent::Released { generation }
}

fn waiting(state: ReleaseState) -> ReleaseTicket {
    match state {
        ReleaseState::Waiting(ticket) => ticket,
        ReleaseState::Ready => panic!("expected a wait"),
    }
}

#[test]
fn open_does_not_start_playing() {
    let mut env = Env::new();
    assert_eq!(env.video.state(), PlaybackState::Idle);
    env.video.open("a.mp4");
    assert_eq!(env.video.state(), PlaybackState::Opening);
    assert_eq!(env.video.path(), Some("a.mp4"));
    env.video.play();
    assert_eq!(env.video.state(), PlaybackState::Opening);
    assert!(env.video.handle(ready(1, 60)));
    assert_eq!(env.video.state(), PlaybackState::Paused);
    assert_eq!(env.video.duration(), secs(60));
    assert_eq!(
        env.take_calls(),
        [PlayerCall::Open("a.mp4".to_owned(), 1), PlayerCall::Muted(false)]
    );
}

#[test]
fn play_pause_end_and_play_again_from_the_start() {
    let mut env = Env::ready();
    assert!(!env.video.keep_awake_wanted());
    env.video.toggle_play();
    assert_eq!(env.video.state(), PlaybackState::Playing);
    assert!(env.video.keep_awake_wanted());
    env.video.toggle_play();
    assert_eq!(env.video.state(), PlaybackState::Paused);
    assert!(!env.video.keep_awake_wanted());
    env.video.play();
    assert!(env.video.handle(PlayerEvent::Ended { generation: 1 }));
    assert_eq!(env.video.state(), PlaybackState::Ended);
    assert_eq!(env.video.position(), secs(60));
    assert!(!env.video.keep_awake_wanted());
    env.take_calls();

    env.video.play();
    assert_eq!(env.video.state(), PlaybackState::Playing);
    assert_eq!(env.video.position(), Duration::ZERO);
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(0)), PlayerCall::Play]);
}

#[test]
fn outside_reasons_pause_and_nothing_resumes() {
    for reason in [PauseReason::Minimized, PauseReason::Dialog, PauseReason::Slideshow] {
        let mut env = Env::ready();
        env.video.play();
        env.video.pause_for(reason);
        assert_eq!(env.video.state(), PlaybackState::Paused);
    }
}

#[test]
fn skips_stay_inside_the_video_and_wait_for_the_seek_before() {
    let mut env = Env::ready();
    env.video.skip_back();
    assert_eq!(env.video.position(), Duration::ZERO);
    env.video.skip_forward();
    env.video.skip_forward();
    assert_eq!(env.video.position(), secs(10));
    // The second target waits for the first seek to land.
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(0))]);
    env.video.handle(position(1, 0));
    assert_eq!(env.video.position(), secs(10));
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(10))]);
    env.video.handle(position(1, 10));
    env.video.seek_to(secs(58));
    env.video.handle(position(1, 58));
    env.video.skip_forward();
    assert_eq!(env.video.position(), secs(60));
    assert_eq!(
        env.take_calls(),
        [PlayerCall::Seek(secs(58)), PlayerCall::Seek(secs(60))]
    );
}

#[test]
fn a_time_sent_before_the_seek_does_not_end_it() {
    let mut env = Env::ready();
    env.video.play();
    env.video.handle(position(1, 10));
    env.take_calls();
    env.video.skip_forward();
    // Was already on its way; the picture is still drawn.
    assert!(env.video.handle(position(1, 10)));
    assert_eq!(env.video.position(), secs(15));
    env.video.skip_forward();
    assert_eq!(env.video.position(), secs(20));
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(15))]);
    env.video.handle(position(1, 10));
    assert!(env.take_calls().is_empty());
    env.video.handle(position(1, 15));
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(20))]);
}

#[test]
fn a_seek_that_lands_elsewhere_does_not_hold_the_later_ones() {
    let mut env = Env::ready();
    env.video.skip_forward();
    for _ in 0..30 {
        env.video.handle(position(1, 20));
    }
    assert_eq!(env.video.position(), secs(5));
    env.video.handle(position(1, 20));
    assert_eq!(env.video.position(), secs(20));
    env.take_calls();
    env.video.skip_forward();
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(25))]);

    // Of unknown length: the end is all that is heard of a seek past it.
    let mut env = Env::new();
    env.video.open("a.mp4");
    env.video.handle(ready(1, 0));
    env.video.skip_forward();
    env.video.handle(PlayerEvent::Ended { generation: 1 });
    env.take_calls();
    env.video.skip_back();
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(0))]);
}

#[test]
fn seeking_back_from_the_end_pauses_there() {
    let mut env = Env::ready();
    env.video.play();
    env.video.handle(PlayerEvent::Ended { generation: 1 });
    env.take_calls();
    env.video.skip_forward();
    assert_eq!(env.video.state(), PlaybackState::Ended);
    assert!(env.take_calls().is_empty());
    env.video.skip_back();
    assert_eq!(env.video.state(), PlaybackState::Paused);
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(55))]);
}

#[test]
fn a_drag_keeps_one_seek_in_flight_and_the_last_target_wins() {
    let mut env = Env::ready();
    env.video.play();
    env.take_calls();
    env.video.begin_drag();
    assert!(env.video.dragging());
    for target in [10, 20, 30] {
        env.video.drag_to(secs(target));
    }
    assert_eq!(env.take_calls(), [PlayerCall::Pause, PlayerCall::Seek(secs(10))]);
    assert_eq!(env.video.position(), secs(30));
    env.video.handle(position(1, 10));
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(30))]);
    env.video.handle(position(1, 29));
    // The pointer says where the thumb is while it is held.
    assert_eq!(env.video.position(), secs(30));
    env.video.end_drag();
    assert!(!env.video.dragging());
    assert_eq!(env.video.state(), PlaybackState::Playing);
    assert_eq!(env.take_calls(), [PlayerCall::Play]);
    env.video.drag_to(secs(40));
    assert!(env.take_calls().is_empty());
}

#[test]
fn a_drag_ends_where_it_is_let_go() {
    let mut env = Env::ready();
    env.video.begin_drag();
    env.video.drag_to(secs(20));
    env.video.end_drag();
    assert_eq!(env.video.state(), PlaybackState::Paused);
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(20))]);

    let mut env = Env::ready();
    env.video.play();
    env.video.begin_drag();
    env.video.drag_to(secs(90));
    assert!(!env.video.handle(PlayerEvent::Ended { generation: 1 }));
    env.take_calls();
    env.video.end_drag();
    assert_eq!(env.video.state(), PlaybackState::Ended);
    assert!(env.take_calls().is_empty());

    // Paused from outside during the drag: it stays paused.
    let mut env = Env::ready();
    env.video.play();
    env.video.begin_drag();
    env.video.pause_for(PauseReason::Minimized);
    env.video.end_drag();
    assert_eq!(env.video.state(), PlaybackState::Paused);
    assert!(!env.take_calls().ends_with(&[PlayerCall::Play]));
}

#[test]
fn nothing_can_be_dragged_without_a_duration() {
    let mut env = Env::new();
    env.video.open("a.mp4");
    env.video.begin_drag();
    env.video.skip_forward();
    assert!(!env.video.dragging());
    env.video.handle(ready(1, 0));
    env.video.begin_drag();
    assert!(!env.video.dragging());
    env.take_calls();
    env.video.skip_forward();
    assert_eq!(env.take_calls(), [PlayerCall::Seek(secs(5))]);
}

#[test]
fn a_failure_is_shown_and_no_sound_is_not_one() {
    let mut env = Env::ready();
    env.video.play();
    assert!(env.video.handle(failed(1, VideoFailure::NoAudio)));
    assert_eq!(env.video.state(), PlaybackState::Playing);
    assert!(env.video.no_audio());
    assert!(env.video.handle(failed(1, VideoFailure::Decode)));
    assert_eq!(env.video.state(), PlaybackState::Failed(VideoFailure::Decode));
    env.take_calls();
    env.video.play();
    env.video.skip_forward();
    assert!(env.take_calls().is_empty());
    env.video.stop();
    assert_eq!(env.video.state(), PlaybackState::Releasing);
    assert_eq!(env.take_calls(), [PlayerCall::Close]);
}

#[test]
fn events_of_a_left_video_are_dropped() {
    let mut env = Env::ready();
    env.video.open("b.mp4");
    assert_eq!(
        env.take_calls(),
        [
            PlayerCall::Close,
            PlayerCall::Open("b.mp4".to_owned(), 2),
            PlayerCall::Muted(false)
        ]
    );
    for stale in [
        ready(1, 9),
        position(1, 9),
        PlayerEvent::Ended { generation: 1 },
        failed(1, VideoFailure::Io),
    ] {
        assert!(!env.video.handle(stale));
    }
    assert_eq!(env.video.state(), PlaybackState::Opening);
    assert_eq!(env.video.duration(), Duration::ZERO);
    assert_eq!(env.video.position(), Duration::ZERO);
    assert!(env.video.handle(released(1)));
    assert_eq!(env.video.state(), PlaybackState::Opening);
    assert!(!env.video.handle(released(1)));
}

#[test]
fn stop_is_releasing_until_the_player_lets_go() {
    let mut env = Env::ready();
    env.video.stop();
    assert_eq!(env.video.state(), PlaybackState::Releasing);
    assert_eq!(env.video.path(), None);
    env.video.stop();
    assert_eq!(env.take_calls(), [PlayerCall::Close]);
    env.video.handle(released(1));
    assert_eq!(env.video.state(), PlaybackState::Idle);
}

#[test]
fn a_player_that_lets_go_by_itself_is_not_closed_again() {
    let mut env = Env::ready();
    env.video.handle(released(1));
    assert_eq!(env.video.state(), PlaybackState::Idle);
    assert_eq!(env.video.release("a.mp4", secs(0)), ReleaseState::Ready);
    assert!(env.take_calls().is_empty());
}

#[test]
fn a_failure_leaves_with_its_video_also_after_the_player_let_go() {
    let mut env = Env::ready();
    env.video.handle(failed(1, VideoFailure::Io));
    env.video.handle(released(1));
    assert_eq!(env.video.state(), PlaybackState::Failed(VideoFailure::Io));
    assert_eq!(env.video.path(), None);
    env.video.stop();
    assert_eq!(env.video.state(), PlaybackState::Idle);
    assert!(env.take_calls().is_empty());
}

#[test]
fn mute_is_kept_for_the_next_video() {
    let mut env = Env::new();
    env.video.toggle_mute();
    assert!(env.video.muted());
    assert!(env.take_calls().is_empty());
    env.video.open("a.mp4");
    assert_eq!(
        env.take_calls(),
        [PlayerCall::Open("a.mp4".to_owned(), 1), PlayerCall::Muted(true)]
    );
    env.video.toggle_mute();
    env.video.set_target_size(640, 480);
    assert_eq!(
        env.take_calls(),
        [PlayerCall::Muted(false), PlayerCall::TargetSize(640, 480)]
    );
}

#[test]
fn release_of_a_file_nothing_holds_is_ready() {
    let mut env = Env::new();
    assert_eq!(env.video.release("a.mp4", secs(0)), ReleaseState::Ready);
    env.video.open("a.mp4");
    env.take_calls();
    assert_eq!(env.video.release("b.mp4", secs(0)), ReleaseState::Ready);
    assert!(env.take_calls().is_empty());
    assert_eq!(env.video.next_deadline(), None);
}

#[test]
fn release_closes_the_video_and_ends_when_the_player_lets_go() {
    for playing in [None, Some(false), Some(true)] {
        let mut env = Env::new();
        env.video.open("C:\\v\\A.mp4");
        if let Some(play) = playing {
            env.video.handle(ready(1, 60));
            if play {
                env.video.play();
            }
        }
        env.take_calls();
        let ticket = waiting(env.video.release("c:\\v\\a.MP4", secs(10)));
        assert_eq!(env.video.state(), PlaybackState::Releasing);
        assert_eq!(env.take_calls(), [PlayerCall::Close]);
        assert_eq!(env.video.next_deadline(), Some(secs(12)));
        assert!(env.video.take_ended_releases(secs(11)).is_empty());
        env.video.handle(released(1));
        assert_eq!(
            env.video.take_ended_releases(secs(11)),
            [(ticket, ReleaseEnd::Released)]
        );
        assert!(env.video.take_ended_releases(secs(20)).is_empty());
        assert_eq!(env.video.state(), PlaybackState::Idle);
    }
}

#[test]
fn release_waits_for_every_open_of_the_file() {
    let mut env = Env::new();
    env.video.open("a.mp4");
    env.video.open("b.mp4");
    env.video.open("a.mp4");
    let first = waiting(env.video.release("a.mp4", secs(0)));
    let second = waiting(env.video.release("a.mp4", secs(1)));
    assert_ne!(first, second);
    env.video.handle(released(3));
    assert!(env.video.take_ended_releases(secs(1)).is_empty());
    env.video.handle(released(1));
    assert_eq!(
        env.video.take_ended_releases(secs(1)),
        [(first, ReleaseEnd::Released), (second, ReleaseEnd::Released)]
    );
}

#[test]
fn release_times_out_after_two_seconds_and_the_file_stays_held() {
    let mut env = Env::ready();
    let ticket = waiting(env.video.release("a.mp4", secs(0)));
    assert!(env.video.take_ended_releases(Duration::from_millis(1999)).is_empty());
    assert_eq!(env.video.take_ended_releases(secs(2)), [(ticket, ReleaseEnd::TimedOut)]);
    assert_eq!(env.video.next_deadline(), None);
    let again = waiting(env.video.release("a.mp4", secs(3)));
    assert_ne!(again, ticket);
}

#[test]
fn a_wait_also_covers_the_file_opened_again() {
    let mut env = Env::ready();
    let ticket = waiting(env.video.release("a.mp4", secs(0)));
    env.video.open("A.mp4");
    env.video.handle(released(1));
    assert!(env.video.take_ended_releases(secs(1)).is_empty());
    env.video.stop();
    env.video.handle(released(2));
    assert_eq!(env.video.take_ended_releases(secs(1)), [(ticket, ReleaseEnd::Released)]);
}
