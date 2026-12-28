//! The video contract (`pr_app::video`, Rust-only): the frame slot, the events, the fakes and the texts.

use std::sync::Arc;
use std::time::Duration;

use pr_app::localization::video_texts;
use pr_app::video::test_support::{FakeVideoPlayer, FakeVideoSource, PlayerCall};
use pr_app::video::{
    FrameSlot, PlayerEvent, VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoPlayer, VideoThumbnailSource,
};

fn frame(generation: u64) -> VideoFrame {
    VideoFrame {
        pixels: Arc::new(vec![0; 4]),
        width: 1,
        height: 1,
        generation,
    }
}

#[test]
fn frame_slot_keeps_its_newest_frame_for_every_reader() {
    let slot = FrameSlot::new();
    assert!(slot.peek().is_none());

    let first = slot.put(frame(1));
    let second = slot.put(frame(2));

    assert!(second > first);
    for _reader in 0..2 {
        let (sequence, shown) = slot.peek().expect("a frame");
        assert_eq!((sequence, shown.generation), (second, 2));
    }
    slot.clear();
    assert!(slot.peek().is_none());
    assert!(slot.put(frame(3)) > second);
}

#[test]
fn every_player_event_names_its_generation() {
    let events = [
        PlayerEvent::Ready {
            generation: 1,
            info: VideoInfo::default(),
        },
        PlayerEvent::Position {
            generation: 2,
            time: Duration::from_secs(1),
        },
        PlayerEvent::Ended { generation: 3 },
        PlayerEvent::Failed {
            generation: 4,
            failure: VideoFailure::Decode,
        },
        PlayerEvent::Released { generation: 5 },
    ];
    let generations: Vec<u64> = events.iter().map(PlayerEvent::generation).collect();
    assert_eq!(generations, [1, 2, 3, 4, 5]);
}

#[test]
fn fakes_record_calls_and_answer_from_their_table() {
    let mut player = FakeVideoPlayer::default();
    let calls = player.calls();
    player.open("a.mp4", 7);
    player.play();
    player.close();
    assert_eq!(
        *calls.lock().unwrap(),
        [
            PlayerCall::Open("a.mp4".to_owned(), 7),
            PlayerCall::Play,
            PlayerCall::Close
        ]
    );

    let mut source = FakeVideoSource::default();
    source.videos.insert("a.mp4".to_owned(), VideoInfo::default());
    assert_eq!(source.info("a.mp4"), Ok(VideoInfo::default()));
    assert_eq!(source.info("b.mp4"), Err(VideoFailure::Io));
    assert!(source.thumbnail("a.mp4", 64).is_ok());
    assert!(source.thumbnail("b.mp4", 64).is_err());
}

#[test]
fn every_failure_has_its_own_text_in_both_languages() {
    let failures = [
        VideoFailure::Unsupported,
        VideoFailure::Decode,
        VideoFailure::NoAudio,
        VideoFailure::NoDevice,
        VideoFailure::Io,
    ];
    let mut texts = Vec::new();
    for code in ["en", "vi"] {
        for failure in failures {
            let text = video_texts::failed(code, "a.mp4", failure);
            assert!(text.starts_with("a.mp4: "), "{text}");
            assert!(!texts.contains(&text), "{text}");
            texts.push(text);
        }
    }
}
