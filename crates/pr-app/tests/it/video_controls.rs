//! The playback controls (`pr_app::video::controls`, Rust-only): geometry, times, visibility and the error card.

use std::time::Duration;

use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::video_texts;
use pr_app::video::VideoFailure;
use pr_app::video::controller::PlaybackState;
use pr_app::video::controls::{self, ControlHit, ControlsLayout};

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn area(width: f64, height: f64) -> RectD {
    RectD {
        x: 0.0,
        y: 0.0,
        width,
        height,
    }
}

fn inside(outer: RectD, inner: RectD) -> bool {
    inner.x >= outer.x && inner.right() <= outer.right() && inner.y >= outer.y && inner.bottom() <= outer.bottom()
}

fn assert_fits(layout: &ControlsLayout, area: RectD) {
    let parts: Vec<RectD> = [
        Some(layout.play),
        Some(layout.seek),
        layout.time,
        Some(layout.mute),
        layout.open,
    ]
    .into_iter()
    .flatten()
    .collect();
    assert!(inside(area, layout.bar), "{layout:?}");
    assert_eq!(layout.bar.bottom(), area.bottom());
    for (index, part) in parts.iter().enumerate() {
        assert!(inside(layout.bar, *part), "{layout:?}");
        if let Some(next) = parts.get(index + 1) {
            assert!(part.right() < next.x, "{layout:?}");
        }
    }
    assert!(layout.seek.width >= controls::MIN_SEEK_WIDTH, "{layout:?}");
}

#[test]
fn the_time_and_then_the_open_button_are_left_out_when_narrow() {
    // (area width, time width, time shown, open shown, seek width)
    for (width, time_width, time, open, seek) in [
        (1280.0, 77.0, true, true, 1059.0),
        (320.0, 77.0, true, true, 99.0),
        (317.0, 77.0, true, true, 96.0),
        (316.0, 77.0, false, true, 180.0),
        (320.0, 133.0, false, true, 184.0),
        (232.0, 77.0, false, true, 96.0),
        (231.0, 77.0, false, false, 135.0),
    ] {
        let area = area(width, 240.0);
        let layout = controls::layout(area, time_width);
        assert_eq!(layout.time.is_some(), time, "{width}");
        assert_eq!(layout.open.is_some(), open, "{width}");
        assert_eq!(layout.seek.width, seek, "{width}");
        assert_fits(&layout, area);
    }
}

#[test]
fn hit_test_names_every_control() {
    let layout = controls::layout(area(320.0, 240.0), 77.0);
    let centre = |rect: RectD| PointD {
        x: rect.x + rect.width / 2.0,
        y: rect.y + rect.height / 2.0,
    };
    assert_eq!(layout.hit(centre(layout.play)), Some(ControlHit::Play));
    assert_eq!(layout.hit(centre(layout.seek)), Some(ControlHit::Seek));
    assert_eq!(layout.hit(centre(layout.mute)), Some(ControlHit::Mute));
    assert_eq!(layout.hit(centre(layout.open.expect("open"))), Some(ControlHit::Open));
    assert_eq!(layout.hit(centre(layout.time.expect("time"))), Some(ControlHit::Bar));
    assert_eq!(layout.hit(PointD { x: 160.0, y: 100.0 }), None);
}

#[test]
fn the_seek_bar_maps_x_to_time_and_back() {
    let layout = controls::layout(area(320.0, 240.0), 77.0);
    let duration = secs(60);
    let (left, width) = (layout.seek.x, layout.seek.width);
    assert_eq!(layout.time_at(left - 50.0, duration), Duration::ZERO);
    assert_eq!(layout.time_at(left + width / 2.0, duration), secs(30));
    assert_eq!(layout.time_at(left + width + 50.0, duration), duration);
    assert_eq!(layout.time_at(f64::NAN, duration), Duration::ZERO);
    assert_eq!(layout.thumb_x(secs(30), duration), left + width / 2.0);
    assert_eq!(layout.thumb_x(secs(90), duration), left + width);
    assert_eq!(layout.thumb_x(secs(30), Duration::ZERO), left);
    let none = controls::layout(area(0.0, 0.0), 77.0);
    assert_eq!(none.time_at(10.0, duration), Duration::ZERO);
}

#[test]
fn times_show_hours_only_from_one_hour() {
    for (position, duration, text) in [
        (0, 0, "0:00 / --:--"),
        (65, 0, "1:05 / --:--"),
        (0, 59, "0:00 / 0:59"),
        (61, 60, "1:00 / 1:00"),
        (0, 3599, "0:00 / 59:59"),
        (5, 3600, "0:00:05 / 1:00:00"),
        (35_999, 36_000, "9:59:59 / 10:00:00"),
    ] {
        assert_eq!(controls::time_text(secs(position), secs(duration)), text);
    }
}

#[test]
fn the_width_to_measure_does_not_follow_the_position() {
    for (duration, text) in [
        (0, "00:00 / --:--"),
        (720, "12:00 / 12:00"),
        (36_000, "10:00:00 / 10:00:00"),
    ] {
        assert_eq!(controls::widest_time_text(secs(duration)), text);
    }
}

#[test]
fn the_bar_hides_only_while_playing_with_the_mouse_still() {
    let moved = secs(10);
    let soon = moved + Duration::from_millis(2499);
    let late = moved + Duration::from_millis(2500);
    assert!(controls::visible(PlaybackState::Playing, false, soon, moved));
    assert!(!controls::visible(PlaybackState::Playing, false, late, moved));
    assert!(controls::visible(PlaybackState::Playing, true, late, moved));
    for state in [PlaybackState::Opening, PlaybackState::Paused, PlaybackState::Ended] {
        assert!(controls::visible(state, false, late, moved));
    }
    for state in [
        PlaybackState::Idle,
        PlaybackState::Releasing,
        PlaybackState::Failed(VideoFailure::Io),
    ] {
        assert!(!controls::visible(state, false, soon, moved));
    }
}

#[test]
fn the_error_card_names_the_codec_and_what_to_install() {
    for language in ["en", "vi"] {
        for (codec, extension) in [
            ("HEVC", "HEVC Video Extensions"),
            ("hvc1", "HEVC Video Extensions"),
            ("H.265", "HEVC Video Extensions"),
            ("AV1", "AV1 Video Extension"),
            ("av01", "AV1 Video Extension"),
        ] {
            let card = controls::error_card(language, "a.mp4", VideoFailure::Unsupported, codec);
            assert_eq!(
                card.message,
                video_texts::failed(language, "a.mp4", VideoFailure::Unsupported)
            );
            assert!(card.codec.expect("codec").ends_with(codec));
            let hint = card.hint.expect("hint");
            assert!(hint.contains(extension) && hint.contains("Microsoft Store"), "{hint}");
            assert!(!hint.contains("http"), "{hint}");
        }
        let plain = controls::error_card(language, "a.mp4", VideoFailure::Unsupported, "H.264");
        assert!(plain.codec.is_some() && plain.hint.is_none());
        assert_eq!(
            controls::error_card(language, "a.mp4", VideoFailure::Decode, "HEVC").hint,
            None
        );
        assert_eq!(
            controls::error_card(language, "a.mp4", VideoFailure::Unsupported, "").codec,
            None
        );
    }
    assert_ne!(video_texts::open_externally("en"), video_texts::open_externally("vi"));
    assert_ne!(
        video_texts::install_hint("en", "x"),
        video_texts::install_hint("vi", "x")
    );
}
