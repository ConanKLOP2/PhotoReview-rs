//! The shell's answers about a real video, made here by the Media Foundation sink writer.
#![cfg(windows)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pr_app::video::{VideoInfoSource, VideoThumbnailSource};
use pr_platform_win::shell_startup::apartment::StaApartment;
use pr_platform_win::video::info::{ShellVideoInfo, ShellWorkers};
use pr_platform_win::video::thumbnail::ShellVideoThumbnails;
use pr_test_support::TempRoot;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup, MFVideoFormat_H264,
    MFVideoFormat_RGB32, MFVideoInterlace_Progressive,
};
use windows::core::{GUID, PCWSTR};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 240;
const FRAMES: i64 = 30;
/// One frame of 30 per second, in 100 ns units.
const FRAME_TICKS: i64 = 333_333;

fn video_type(subtype: &GUID) -> windows::core::Result<IMFMediaType> {
    let pair = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    // SAFETY: a new media type of this thread, given only live GUIDs and plain numbers.
    unsafe {
        let media = MFCreateMediaType()?;
        media.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        media.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        media.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0.unsigned_abs())?;
        media.SetUINT64(&MF_MT_FRAME_SIZE, pair(WIDTH, HEIGHT))?;
        media.SetUINT64(&MF_MT_FRAME_RATE, pair(30, 1))?;
        media.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        Ok(media)
    }
}

/// One second of grey H.264.
fn write_clip(path: &Path) -> windows::core::Result<()> {
    let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
    let bytes = WIDTH * HEIGHT * 4;
    let output = video_type(&MFVideoFormat_H264)?;
    let input = video_type(&MFVideoFormat_RGB32)?;
    // SAFETY: Media Foundation is started by the caller; every object lives in this block, `wide` is NUL-terminated,
    // and the locked buffer is written within its `bytes` capacity before it is unlocked.
    unsafe {
        output.SetUINT32(&MF_MT_AVG_BITRATE, 500_000)?;
        let writer = MFCreateSinkWriterFromURL(PCWSTR(wide.as_ptr()), None, None)?;
        let stream = writer.AddStream(&output)?;
        writer.SetInputMediaType(stream, &input, None)?;
        writer.BeginWriting()?;
        for frame in 0..FRAMES {
            let buffer = MFCreateMemoryBuffer(bytes)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            std::ptr::write_bytes(data, 0x80, bytes as usize);
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(frame * FRAME_TICKS)?;
            sample.SetSampleDuration(FRAME_TICKS)?;
            writer.WriteSample(stream, &sample)?;
        }
        writer.Finalize()
    }
}

#[test]
#[ignore = "native: shell handlers"]
fn shell_sources_real_clip_read_and_released() {
    let _apartment = StaApartment::enter().expect("an apartment");
    let root = TempRoot::new("video-shell");
    let clip = root.join("clip.mp4");
    // SAFETY: balanced by `MFShutdown` below; the writer and its objects are gone by then.
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) }.expect("Media Foundation");
    let written = write_clip(&clip);
    // SAFETY: pairs the successful `MFStartup` above.
    let _ = unsafe { MFShutdown() };
    written.expect("a clip");

    let path = clip.to_string_lossy().into_owned();
    let workers = Arc::new(ShellWorkers::new());
    let info = ShellVideoInfo::new(Arc::clone(&workers)).info(&path).expect("info");
    assert_eq!((info.width, info.height, info.codec.as_str()), (WIDTH, HEIGHT, "H.264"));
    assert!((info.duration.as_secs_f64() - 1.0).abs() < 0.2, "{:?}", info.duration);
    assert!((info.fps - 30.0).abs() < 0.5, "{}", info.fps);

    let picture = ShellVideoThumbnails::new(Arc::clone(&workers))
        .thumbnail(&path, 128)
        .expect("a thumbnail");
    assert!(picture.width <= 128 && picture.height <= 128);
    assert_eq!(
        picture.pixels.len(),
        picture.width as usize * picture.height as usize * 4
    );

    assert!(workers.wait_released(&path, Duration::from_secs(10)));
    std::fs::remove_file(&clip).expect("no handle is left on the clip");
}
