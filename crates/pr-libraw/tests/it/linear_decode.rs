//! The 16-bit linear decode of `LibRawDecoder` over the scripted fakes (Rust only, no C# twin): setter order, refusals,
//! cancellation, the blend scale, the sample conversion and the memory admission. The real DLL is covered by the ignored
//! test in `synthetic_raw.rs`.

use crate::support;

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};
use pr_libraw::decoder::{
    LINEAR_UNAVAILABLE_MESSAGE, LibRawDecoder, MAX_QUEUED_PRELOAD_DECODES, NO_MULTIPLIERS_MESSAGE,
    NOT_ENOUGH_MEMORY_MESSAGE, STAGE_UNPACKED, UNSUPPORTED_PROCESSED_IMAGE_MESSAGE, blend_scale,
};
use pr_libraw::full_decode_gate::FullDecodeGate;
use pr_libraw::memory_guard::{RawBufferFamily, estimate_linear_peak_bytes};
use support::{FakeApi, FakeCodec, FakeImage, Log, Script, memory_source, request, stage_logger};

/// A 16-bit bitmap holding `samples` in native byte order.
fn bitmap16(width: u16, height: u16, colors: u16, samples: &[u16]) -> FakeImage {
    let mut image = FakeImage::bitmap(width, height, colors);
    image.data = samples.iter().flat_map(|sample| sample.to_ne_bytes()).collect();
    image.header.bits = 16;
    image.header.data_size = u32::try_from(image.data.len()).expect("small fake image");
    image
}

/// A 2 x 1 colour photo.
fn script() -> Script {
    Script {
        image: Ok(bitmap16(2, 1, 3, &[0, 1, 65_535, 256, 513, 40_000])),
        ..Script::default()
    }
}

fn decoder(script: Script, log: &Log, total: i64) -> LibRawDecoder {
    let codec = Arc::new(FakeCodec {
        log: log.clone(),
        fail: false,
    });
    LibRawDecoder::new(codec, FakeApi::arc(script, log), memory_source(total, 0))
        .with_gate(FullDecodeGate::new(MAX_QUEUED_PRELOAD_DECODES))
}

fn decode(script: Script, log: &Log, highlight: HighlightMode) -> Result<LinearImage, DecodeError> {
    decoder(script, log, 0)
        .with_stage_observer(stage_logger(log))
        .decode_linear(&request("C:\\x.raw"), highlight, &CancelToken::new())
}

#[test]
fn blend_decode_sets_everything_before_the_open_and_reads_the_multipliers_after_processing() {
    let log = Log::default();

    decode(script(), &log, HighlightMode::Blend).expect("linear decode");

    assert_eq!(
        log.lines(),
        [
            "init",
            "progress",
            "set_output_color(1)",
            "set_output_bps(16)",
            "set_no_auto_bright(1)",
            "set_gamma(0,1)",
            "set_gamma(1,1)",
            "set_highlight(2)",
            "try_set_use_camera_wb(1,16,1)",
            "stage:configured",
            "open_wfile:C:\\x.raw",
            "stage:opened",
            "unpack",
            "stage:unpacked",
            "dcraw_process",
            "stage:processed",
            "pre_mul(0)",
            "pre_mul(1)",
            "pre_mul(2)",
            "pre_mul(3)",
            "make_mem_image",
            "libraw_close",
            "stage:handle-closed",
        ]
    );
}

#[test]
fn clip_decode_uses_highlight_mode_zero_and_scale_one_without_reading_multipliers() {
    let log = Log::default();
    let script = Script {
        pre_mul: [0.0; 4],
        ..script()
    };

    let image = decode(script, &log, HighlightMode::Clip).expect("linear decode");

    assert_eq!(image.scale, 1.0);
    let lines = log.lines();
    assert!(lines.iter().any(|line| line == "set_highlight(0)"), "{lines:?}");
    assert!(!lines.iter().any(|line| line.starts_with("pre_mul")), "{lines:?}");
}

#[test]
fn decode_returns_the_sixteen_bit_samples_and_the_blend_scale() {
    let script = Script {
        pre_mul: [1.0, 0.5, 0.8, 0.0],
        ..script()
    };

    let image = decode(script, &Log::default(), HighlightMode::Blend).expect("linear decode");

    assert_eq!(
        image,
        LinearImage {
            width: 2,
            height: 1,
            rgb: vec![0, 1, 65_535, 256, 513, 40_000],
            scale: 2.0,
        }
    );
}

#[test]
fn gray_samples_are_repeated_into_three_channels() {
    let script = Script {
        image: Ok(bitmap16(2, 1, 1, &[7, 65_000])),
        ..script()
    };

    let image = decode(script, &Log::default(), HighlightMode::Clip).expect("linear decode");

    assert_eq!(image.rgb, [7, 7, 7, 65_000, 65_000, 65_000]);
}

#[test]
fn blend_scale_ignores_multipliers_that_are_not_positive() {
    assert_eq!(blend_scale([1.0, 0.5, 0.0, -0.25]), Some(2.0));
    assert_eq!(blend_scale([0.0, f32::NAN, f32::INFINITY, 0.25]), Some(4.0));
    assert_eq!(blend_scale([0.0; 4]), None);
    assert_eq!(blend_scale([f32::NAN, -1.0, f32::INFINITY, 0.0]), None);
}

#[test]
fn all_zero_multipliers_fail_the_blend_decode_before_the_image_is_made() {
    let log = Log::default();
    let script = Script {
        pre_mul: [0.0; 4],
        ..script()
    };

    let error = decode(script, &log, HighlightMode::Blend).expect_err("no multiplier to scale by");

    assert!(matches!(error, DecodeError::InvalidData { .. }), "{error:?}");
    assert_eq!(error.message(), NO_MULTIPLIERS_MESSAGE);
    let lines = log.lines();
    assert!(!lines.iter().any(|line| line == "make_mem_image"), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some("libraw_close"));
}

#[test]
fn decode_is_refused_before_the_open_when_an_output_setting_cannot_be_applied() {
    let unproven_layout = Script {
        camera_wb_ok: false,
        ..script()
    };
    let missing_export = Script {
        linear_setters_ok: false,
        ..script()
    };
    for refused in [unproven_layout, missing_export] {
        let log = Log::default();

        let error = decode(refused, &log, HighlightMode::Blend).expect_err("refused");

        assert!(matches!(error, DecodeError::NotSupported { .. }), "{error:?}");
        assert_eq!(error.message(), LINEAR_UNAVAILABLE_MESSAGE);
        let lines = log.lines();
        assert!(!lines.iter().any(|line| line.starts_with("open_")), "{lines:?}");
        assert_eq!(lines.last().map(String::as_str), Some("libraw_close"));
    }
}

#[test]
fn a_native_error_code_stops_the_decode_before_the_next_step_and_closes_the_handle() {
    let failed_open = Script {
        open_codes: [-2].into(),
        ..script()
    };
    let failed_unpack = Script {
        unpack_code: -2,
        ..script()
    };
    let failed_process = Script {
        process_code: -2,
        ..script()
    };
    let cases: [(Script, &str, &[&str]); 3] = [
        (
            failed_open,
            "open RAW file",
            &["unpack", "dcraw_process", "make_mem_image"],
        ),
        (failed_unpack, "unpack RAW data", &["dcraw_process", "make_mem_image"]),
        (failed_process, "process RAW data", &["make_mem_image"]),
    ];
    for (failing, operation, not_reached) in cases {
        let log = Log::default();

        let error = decode(failing, &log, HighlightMode::Blend).expect_err(operation);

        assert!(matches!(error, DecodeError::InvalidData { .. }), "{error:?}");
        assert_eq!(
            error.message(),
            format!("LibRaw could not {operation}: LibRaw error -2")
        );
        let lines = log.lines();
        assert!(
            !lines.iter().any(|line| not_reached.contains(&line.as_str())),
            "{lines:?}"
        );
        assert_eq!(lines.last().map(String::as_str), Some("libraw_close"));
    }
}

#[test]
fn a_canceled_token_starts_no_handle() {
    let log = Log::default();
    let token = CancelToken::new();
    token.cancel();

    let error = decoder(script(), &log, 0)
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Blend, &token)
        .expect_err("canceled");

    assert!(matches!(error, DecodeError::Canceled), "{error:?}");
    assert!(log.lines().is_empty(), "{:?}", log.lines());
}

#[test]
fn a_cancel_after_unpack_stops_before_processing_and_the_handle_is_closed() {
    let log = Log::default();
    let token = CancelToken::new();
    let cancel = token.clone();
    let decoder = decoder(script(), &log, 0).with_stage_observer(Arc::new(move |stage: &str| {
        if stage == STAGE_UNPACKED {
            cancel.cancel();
        }
        Ok(())
    }));

    let error = decoder
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Blend, &token)
        .expect_err("canceled");

    assert!(matches!(error, DecodeError::Canceled), "{error:?}");
    let lines = log.lines();
    assert!(!lines.iter().any(|line| line == "dcraw_process"), "{lines:?}");
    assert_eq!(lines.last().map(String::as_str), Some("libraw_close"));
    // The progress handler got the caller's token (a clone shares the flag).
    assert!(log.tokens().iter().all(CancelToken::is_canceled));
    assert_eq!(log.tokens().len(), 1);
}

#[test]
fn a_cancel_while_the_image_is_made_returns_canceled() {
    let token = CancelToken::new();
    let script = Script {
        cancel_in_make_mem_image: Some(token.clone()),
        ..script()
    };

    let error = decoder(script, &Log::default(), 0)
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Clip, &token)
        .expect_err("canceled");

    assert!(matches!(error, DecodeError::Canceled), "{error:?}");
}

#[test]
fn an_eight_bit_or_short_image_is_rejected() {
    let eight_bit = Script {
        image: Ok(FakeImage::bitmap(2, 1, 3)),
        ..script()
    };
    let error = decode(eight_bit, &Log::default(), HighlightMode::Clip).expect_err("8 bit");
    assert_eq!(error.message(), UNSUPPORTED_PROCESSED_IMAGE_MESSAGE);

    let short = Script {
        image: Ok(bitmap16(2, 1, 3, &[1, 2, 3, 4, 5])),
        ..script()
    };
    let error = decode(short, &Log::default(), HighlightMode::Clip).expect_err("one sample short");
    assert!(matches!(error, DecodeError::InvalidData { .. }), "{error:?}");
}

#[test]
fn linear_peak_is_nineteen_bytes_per_bayer_pixel_and_twenty_five_for_linear_data() {
    let estimate = |family| estimate_linear_peak_bytes(100, 100, 100, 100, family);

    assert_eq!(estimate(RawBufferFamily::Bayer), 190_000);
    assert_eq!(estimate(RawBufferFamily::Linear), 250_000);
    assert_eq!(estimate(RawBufferFamily::Float), 410_000);
    // An unknown sensor size is taken from the output size; a larger sensor counts in full.
    assert_eq!(
        estimate_linear_peak_bytes(100, 100, 0, 0, RawBufferFamily::Bayer),
        190_000
    );
    assert_eq!(
        estimate_linear_peak_bytes(100, 100, 200, 100, RawBufferFamily::Bayer),
        210_000
    );
    assert_eq!(estimate_linear_peak_bytes(0, 100, 100, 100, RawBufferFamily::Bayer), 0);
}

#[test]
fn a_decode_that_does_not_fit_in_memory_is_refused_before_unpack() {
    let large = Script {
        width: 100,
        height: 100,
        raw_width: 100,
        raw_height: 100,
        ..script()
    };
    let log = Log::default();
    let error = decoder(large.clone(), &log, 189_999)
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Clip, &CancelToken::new())
        .expect_err("one byte short");
    assert_eq!(error.message(), NOT_ENOUGH_MEMORY_MESSAGE);
    assert!(!log.lines().iter().any(|line| line == "unpack"), "{:?}", log.lines());

    decoder(large, &Log::default(), 190_000)
        .decode_linear(&request("C:\\x.raw"), HighlightMode::Clip, &CancelToken::new())
        .expect("exactly fits");
}
