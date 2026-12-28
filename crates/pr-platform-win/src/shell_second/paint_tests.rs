use std::any::Any;

use pr_app::services::render::{GpuImage, GpuImageCache, RenderError, TextLayout};
use pr_app::viewport::render_geometry::ImageInterpolation;
use pr_imaging::pixels::PixelLayout;

use super::*;
use crate::host::error::HostError;
use crate::host::frame_clock::base::{FrameHandler, FrameHandlerId};
use crate::shell_second::MainCells;

struct FakeImage(i64);

impl GpuImage for FakeImage {
    fn pixel_buffer_id(&self) -> i64 {
        self.0
    }
    fn pixel_width(&self) -> i32 {
        1
    }
    fn pixel_height(&self) -> i32 {
        1
    }
    fn gpu_bytes(&self) -> i64 {
        4
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct FakeCache;

impl GpuImageCache for FakeCache {
    fn get_or_upload(&self, pixels: &PixelBuffer) -> Result<Rc<dyn GpuImage>, RenderError> {
        Ok(Rc::new(FakeImage(pixels.id())))
    }
    fn prefetch(&self, _: &Arc<PixelBuffer>) -> Result<(), RenderError> {
        Ok(())
    }
    fn retain(&self, _: &[i64]) -> Result<(), RenderError> {
        Ok(())
    }
    fn budget_bytes(&self) -> i64 {
        0
    }
    fn set_budget_bytes(&self, _: i64) -> Result<(), RenderError> {
        Ok(())
    }
    fn clear(&self) {}
}

impl PrefetchStatus for FakeCache {
    fn is_fully_uploaded(&self, _: i64) -> bool {
        true
    }
    fn subscribe_upload_completed(&self, _: Rc<dyn Fn(i64)>) -> u64 {
        1
    }
    fn unsubscribe_upload_completed(&self, _: u64) {}
}

struct FakeClock;

impl HostFrameClock for FakeClock {
    fn subscribe(&self, _: FrameHandler) -> FrameHandlerId {
        1
    }
    fn unsubscribe(&self, _: FrameHandlerId) {}
    fn request_frame(&self) {}
    fn is_armed(&self) -> bool {
        false
    }
    fn tick_count(&self) -> i64 {
        0
    }
    fn wait_handle(&self) -> isize {
        0
    }
    fn deadline_timestamp(&self) -> i64 {
        i64::MAX
    }
    fn ticks_until_deadline(&self) -> i64 {
        i64::MAX
    }
    fn on_signaled(&self) -> Result<bool, HostError> {
        Ok(false)
    }
    fn on_deadline(&self) -> Result<bool, HostError> {
        Ok(false)
    }
    fn dispose(&self) {}
}

/// 7 DIP per character, 18 DIP high, cut at the maximum width like the ellipsis of the real renderer.
struct FakeLayout {
    text: String,
    size: SizeD,
}

impl TextLayout for FakeLayout {
    fn size(&self) -> SizeD {
        self.size
    }
    fn text(&self) -> &str {
        &self.text
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

struct FakeText;

impl TextRenderer for FakeText {
    fn create_layout(
        &self,
        text: &str,
        _: &TextStyle,
        max_width: f64,
        _: TextTrimming,
    ) -> Result<Box<dyn TextLayout>, RenderError> {
        let width = (text.chars().count() as f64 * 7.0).min(max_width);
        Ok(Box::new(FakeLayout {
            text: text.to_owned(),
            size: SizeD { width, height: 18.0 },
        }))
    }
}

#[derive(Default)]
struct Recording {
    images: Vec<(i64, RectD)>,
    texts: Vec<(String, PointD)>,
    clears: usize,
}

impl DrawContext for Recording {
    fn clear(&mut self, _: ColorF) {
        self.clears += 1;
    }
    fn draw_image(
        &mut self,
        image: &dyn GpuImage,
        destination: RectD,
        _: Option<RectD>,
        _: ImageInterpolation,
        _: f32,
    ) {
        self.images.push((image.pixel_buffer_id(), destination));
    }
    fn fill_rectangle(&mut self, _: RectD, _: ColorF) {}
    fn fill_rounded_rectangle(&mut self, _: RectD, _: f64, _: ColorF) {}
    fn draw_rectangle(&mut self, _: RectD, _: ColorF, _: f64) {}
    fn draw_text(&mut self, layout: &dyn TextLayout, origin: PointD, _: ColorF) -> Result<(), RenderError> {
        self.texts.push((layout.text().to_owned(), origin));
        Ok(())
    }
    fn push_clip(&mut self, _: RectD) {}
    fn pop_clip(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
    fn push_opacity(&mut self, _: f32) {}
    fn pop_opacity(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
    fn try_read_pixels(&mut self) -> Result<Option<PixelBuffer>, RenderError> {
        Ok(None)
    }
}

const LONG_EN: &str = "A very long file name of a holiday photograph that cannot fit in one line of a small window.jpg";
const LONG_VI: &str = "Tên tệp rất dài của một bức ảnh chụp trong kỳ nghỉ, không vừa một dòng của cửa sổ nhỏ.jpg";

fn painter() -> Painter {
    Painter::new(
        Rc::new(FakeCache),
        Rc::new(FakeClock),
        Rc::new(|| {}),
        Rc::new(|_: Duration, _: Box<dyn FnOnce()>| {}),
        Rc::new(FakeText),
    )
}

fn buffer(width: i32, height: i32) -> Arc<PixelBuffer> {
    Arc::new(PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).unwrap())
}

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn frame(client: SizeD, view: SecondFrameContent) -> SecondFrame {
    SecondFrame {
        client,
        dpi: 1.0,
        view,
        caption: Some(LONG_EN.to_owned()),
        main: None,
        cells: None,
    }
}

fn cells(count: usize) -> MainCells {
    MainCells {
        images: (0..count).map(|_| Some(buffer(40, 30))).collect(),
        selected: Some(0),
        view: SyncView::fit(),
    }
}

fn inside(rect: RectD, client: SizeD) -> bool {
    rect.x >= -1e-9 && rect.y >= -1e-9 && rect.right() <= client.width + 1e-9 && rect.bottom() <= client.height + 1e-9
}

#[test]
fn every_content_and_size_gets_its_items_inside_the_client() {
    for (width, height) in [(320.0, 240.0), (1920.0, 1080.0), (1080.0, 1920.0)] {
        for scale in [1.0, 1.5, 2.0] {
            let client = size(width / scale, height / scale);
            let captioned = client.height >= 160.0;
            let views = [
                SecondFrameContent::Follow,
                SecondFrameContent::Locked,
                SecondFrameContent::Pair { locked: None },
                SecondFrameContent::MainCells,
            ];
            for view in views {
                let mut frame = frame(client, view);
                frame.dpi = scale;
                frame.cells = Some(cells(2));
                let items = layout(&frame, Some((600, 400)));
                assert_eq!(items.len(), 1 + usize::from(captioned), "{client:?} {items:?}");
                if let DrawItem::Picture { destination } = items[0] {
                    assert!(inside(destination, client), "{destination:?}");
                }
                if let Some(DrawItem::Caption { max_text_width }) = items.get(1) {
                    let (plate, origin) = caption_plate(client, size(10_000.0, 18.0), *max_text_width);
                    assert!(inside(plate, client), "{plate:?}");
                    assert!(plate.width <= client.width * 0.9 + 1e-9);
                    assert!(plate.contains(origin));
                }
            }
            let empty = frame(client, SecondFrameContent::Empty("No photo".to_owned()));
            assert!(matches!(layout(&empty, None).as_slice(), [DrawItem::Message { .. }]));
            assert!(layout(&frame(client, SecondFrameContent::Grid), None).is_empty());
        }
    }
}

#[test]
fn degenerate_frames_draw_nothing_they_should_not() {
    let tiny = frame(size(1.0, 1.0), SecondFrameContent::Follow);
    assert_eq!(layout(&tiny, Some((600, 400))).len(), 1);
    assert!(layout(&frame(size(0.0, 100.0), SecondFrameContent::Follow), Some((6, 4))).is_empty());
    assert!(
        layout(
            &frame(size(f64::NAN, f64::NAN), SecondFrameContent::Follow),
            Some((6, 4))
        )
        .is_empty()
    );

    let mut none = frame(size(800.0, 600.0), SecondFrameContent::MainCells);
    none.caption = None;
    assert!(layout(&none, None).is_empty());
    for count in [0, 1, 5] {
        none.cells = Some(cells(count));
        assert!(layout(&none, None).is_empty(), "{count} cells");
    }
}

#[test]
fn the_main_zoom_is_taken_only_for_a_photo_of_the_same_shape() {
    let client = size(800.0, 600.0);
    let mut main = MainPictureSnapshot {
        is_fit: false,
        image: RectD {
            x: -500.0,
            y: -350.0,
            width: 2000.0,
            height: 1400.0,
        },
        client: size(1000.0, 700.0),
        dpi: 1.0,
        source: (400, 280),
    };
    assert_eq!(
        picture_destination(client, 1.0, Some(&main), (200, 140)),
        RectD {
            x: -600.0,
            y: -400.0,
            width: 2000.0,
            height: 1400.0,
        }
    );
    let fitted = RectD {
        x: 100.0,
        y: 0.0,
        width: 600.0,
        height: 600.0,
    };
    assert_eq!(picture_destination(client, 1.0, Some(&main), (100, 100)), fitted);
    main.image.width = f64::NAN;
    assert_eq!(picture_destination(client, 1.0, Some(&main), (200, 140)).width, 800.0);
}

#[test]
fn a_followed_frame_takes_the_main_zoom_at_the_dpi_of_its_window() {
    let mut follow = frame(size(800.0, 600.0), SecondFrameContent::Follow);
    follow.caption = None;
    follow.main = Some(MainPictureSnapshot {
        is_fit: false,
        image: RectD {
            x: -500.0,
            y: -350.0,
            width: 2000.0,
            height: 1400.0,
        },
        client: size(1000.0, 700.0),
        dpi: 1.0,
        source: (400, 280),
    });
    for view in [SecondFrameContent::Follow, SecondFrameContent::Locked] {
        follow.view = view;
        for (dpi, x, y, width, height) in [
            (1.0, -600.0, -400.0, 2000.0, 1400.0),
            (2.0, -100.0, -50.0, 1000.0, 700.0),
        ] {
            follow.dpi = dpi;
            let destination = RectD { x, y, width, height };
            assert_eq!(
                layout(&follow, Some((200, 140))),
                vec![DrawItem::Picture { destination }]
            );
        }
    }
}

#[test]
fn caption_and_message_are_drawn_in_both_languages() {
    let painter = painter();
    let client = size(800.0, 600.0);
    for text in [LONG_EN, LONG_VI] {
        let mut captioned = frame(client, SecondFrameContent::Follow);
        captioned.caption = Some(text.to_owned());
        let mut context = Recording::default();
        painter.draw(&mut context, &captioned);
        assert_eq!(context.texts.len(), 1);
        assert_eq!(context.texts[0].0, text);
        assert!(context.texts[0].1.x >= 0.0 && context.texts[0].1.y < client.height);
    }
    let mut context = Recording::default();
    painter.draw(
        &mut context,
        &frame(client, SecondFrameContent::Empty("abcd".to_owned())),
    );
    // 4 characters are 28 x 18 DIP, in the middle of 800 x 600.
    assert_eq!(context.texts, vec![("abcd".to_owned(), PointD { x: 386.0, y: 291.0 })]);
}

#[test]
fn every_content_draws_its_photos_and_keeps_their_bitmaps() {
    let painter = painter();
    let client = size(1920.0, 1080.0);
    let current = buffer(600, 400);
    let locked = buffer(400, 600);
    painter.set_picture(Some(Arc::clone(&current)), true);

    let mut context = Recording::default();
    let pair = SecondFrameContent::Pair {
        locked: Some(Arc::clone(&locked)),
    };
    painter.draw(&mut context, &frame(client, pair));
    let drawn: Vec<i64> = context.images.iter().map(|image| image.0).collect();
    assert_eq!(drawn, vec![locked.id(), current.id()]);
    let mut expected = vec![locked.id(), current.id()];
    expected.sort_unstable();
    assert_eq!(painter.retained_ids(), expected);

    let mut grid = frame(client, SecondFrameContent::MainCells);
    let shown = cells(4);
    let mut expected: Vec<i64> = shown.images.iter().flatten().map(|image| image.id()).collect();
    grid.cells = Some(shown);
    let mut context = Recording::default();
    painter.draw(&mut context, &grid);
    assert_eq!(context.images.len(), 4);
    expected.push(current.id());
    expected.sort_unstable();
    assert_eq!(painter.retained_ids(), expected);

    let mut context = Recording::default();
    painter.draw(&mut context, &frame(client, SecondFrameContent::Locked));
    assert_eq!(context.images.len(), 1);
    assert_eq!(painter.retained_ids(), vec![current.id()]);
}

#[test]
fn a_crossfade_needs_a_file_change_and_the_setting() {
    let client = size(800.0, 600.0);
    for (transition, is_file_change, fades) in [
        (Some(Duration::from_millis(100)), true, true),
        (Some(Duration::from_millis(100)), false, false),
        (None, true, false),
    ] {
        let painter = painter();
        painter.set_viewing(ScalingQuality::HighQuality, transition);
        let (first, second) = (buffer(60, 40), buffer(60, 40));
        painter.set_picture(Some(Arc::clone(&first)), true);
        painter.draw(&mut Recording::default(), &frame(client, SecondFrameContent::Follow));
        painter.set_picture(Some(Arc::clone(&second)), is_file_change);
        let mut expected = vec![second.id()];
        if fades {
            expected.push(first.id());
        }
        expected.sort_unstable();
        assert_eq!(painter.retained_ids(), expected, "{transition:?} {is_file_change}");
    }
}

#[test]
fn none_clear_and_dispose_drop_the_picture() {
    let painter = painter();
    painter.set_viewing(ScalingQuality::HighQuality, Some(Duration::from_millis(100)));
    let client = size(800.0, 600.0);
    let follow = frame(client, SecondFrameContent::Follow);
    for drop_picture in [
        (|painter: &Painter| painter.set_picture(None, true)) as fn(&Painter),
        |painter| painter.clear(),
        |painter| painter.dispose(),
    ] {
        painter.set_picture(Some(buffer(60, 40)), true);
        painter.draw(&mut Recording::default(), &follow);
        drop_picture(&painter);
        let mut context = Recording::default();
        painter.draw(&mut context, &follow);
        assert_eq!((context.clears, context.images.len()), (1, 0));
        assert!(painter.retained_ids().is_empty());
    }
}
