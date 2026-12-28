//! Rust-only: pages composed from a fake picture source, with the real WIC scaler and DirectWrite on a software
//! target. Nothing is shown and no file is touched.
#![cfg(windows)]

use std::sync::Arc;

use pr_app::coordinators::reduced_picture::{PagePicture, ReducedPictureError};
use pr_core::output::layout::{FULL_CROP, ImageSlot, Line, Page, Rect, TextAlign, TextRole, TextSlot};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::output::compose::{ComposeError, ComposedPage, compose, page_pixels};

/// 10 pixels per millimetre.
const DPI: u32 = 254;
/// Blue, green, red, unused.
const RED: [u8; 4] = [0, 0, 255, 0];
const BLUE: [u8; 4] = [255, 0, 0, 0];
const GREEN: [u8; 4] = [0, 255, 0, 0];
const WHITE: [u8; 3] = [255, 255, 255];

fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

/// 400 x 200 pixels at [`DPI`].
fn sheet() -> Rect {
    rect(0.0, 0.0, 40.0, 20.0)
}

fn slot(photo: usize, rect: Rect) -> ImageSlot {
    ImageSlot {
        photo,
        rect,
        crop: FULL_CROP,
        quarter_turn: false,
    }
}

fn page(images: Vec<ImageSlot>) -> Page {
    Page {
        images,
        ..Page::default()
    }
}

/// The left half in `left`, the right half in `right`.
fn halves(width: i32, height: i32, layout: PixelLayout, left: [u8; 4], right: [u8; 4]) -> PagePicture {
    let mut pixels = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let row = usize::try_from(width).expect("width") * 4;
    for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let x = at % (row / 4);
        pixel.copy_from_slice(if x < row / 8 { &left } else { &right });
    }
    PagePicture {
        pixels: Arc::new(pixels),
        preview_only: false,
        original_width: width,
        original_height: height,
    }
}

fn plain(width: i32, height: i32, colour: [u8; 4]) -> PagePicture {
    halves(width, height, PixelLayout::Bgr32, colour, colour)
}

/// Composes `page` with the same picture for every photo, and the longest sides it was asked for.
fn draw(page: &Page, picture: &PagePicture) -> (ComposedPage, Vec<(usize, i32)>) {
    let mut asked = Vec::new();
    let composed = compose(
        sheet(),
        page,
        DPI,
        &mut |photo, side| {
            asked.push((photo, side));
            Ok(picture.clone())
        },
        &|_| None,
        &CancelToken::new(),
    )
    .expect("compose");
    (composed, asked)
}

fn at(page: &ComposedPage, x: i32, y: i32) -> [u8; 3] {
    let row = page.pixels.get_row(y).expect("row");
    let from = usize::try_from(x).expect("x") * 4;
    [row[from], row[from + 1], row[from + 2]]
}

fn bgr(colour: [u8; 4]) -> [u8; 3] {
    [colour[0], colour[1], colour[2]]
}

#[test]
fn a_picture_fills_its_slot_and_the_rest_stays_white() {
    let (composed, asked) = draw(&page(vec![slot(0, rect(1.0, 1.0, 4.0, 2.0))]), &plain(40, 20, RED));

    assert_eq!((composed.pixels.width(), composed.pixels.height()), (400, 200));
    assert_eq!(asked, [(0, 40)]);
    for (x, y) in [(10, 10), (49, 29), (30, 20)] {
        assert_eq!(at(&composed, x, y), bgr(RED), "{x} {y}");
    }
    for (x, y) in [(9, 10), (50, 10), (10, 9), (10, 30), (399, 199)] {
        assert_eq!(at(&composed, x, y), WHITE, "{x} {y}");
    }
    let report = &composed.photos[0];
    assert!(!report.preview_only && !report.low_dpi && report.failed.is_none());
}

#[test]
fn the_crop_of_the_slot_is_drawn() {
    let mut cropped = slot(0, rect(1.0, 1.0, 2.0, 2.0));
    cropped.crop = rect(0.5, 0.0, 0.5, 1.0);

    let (composed, asked) = draw(&page(vec![cropped]), &halves(40, 20, PixelLayout::Bgr32, RED, BLUE));

    assert_eq!(asked, [(0, 40)]);
    for (x, y) in [(10, 10), (29, 29), (10, 29)] {
        assert_eq!(at(&composed, x, y), bgr(BLUE), "{x} {y}");
    }
    assert_eq!(at(&composed, 30, 10), WHITE);
}

#[test]
fn a_quarter_turn_is_clockwise() {
    let mut turned = slot(0, rect(1.0, 1.0, 2.0, 4.0));
    turned.quarter_turn = true;

    let (composed, asked) = draw(&page(vec![turned]), &halves(40, 20, PixelLayout::Bgr32, RED, BLUE));

    assert_eq!(asked, [(0, 40)]);
    assert_eq!(at(&composed, 20, 15), bgr(RED), "the left side is on top");
    assert_eq!(at(&composed, 20, 45), bgr(BLUE));
    assert_eq!(at(&composed, 35, 15), WHITE);
}

#[test]
fn a_transparent_picture_is_drawn_over_white() {
    // Premultiplied: nothing on the left, half a red on the right.
    let picture = halves(40, 20, PixelLayout::Pbgra32, [0, 0, 0, 0], [0, 0, 128, 128]);

    let (composed, _) = draw(&page(vec![slot(0, rect(1.0, 1.0, 4.0, 2.0))]), &picture);

    assert_eq!(at(&composed, 12, 12), WHITE);
    assert_eq!(at(&composed, 45, 12), [127, 127, 255]);
}

#[test]
fn a_large_picture_and_a_slot_of_one_pixel_are_drawn() {
    let images = vec![slot(0, rect(1.0, 1.0, 4.0, 4.0)), slot(0, rect(20.0, 5.0, 0.01, 0.01))];

    let (composed, asked) = draw(&page(images), &plain(400, 400, GREEN));

    assert_eq!(asked, [(0, 40)], "one picture for both slots, of the larger one");
    assert_eq!(at(&composed, 30, 30), bgr(GREEN));
    assert_eq!(at(&composed, 200, 50), bgr(GREEN));
    assert_eq!(at(&composed, 201, 50), WHITE);
}

#[test]
fn a_preview_and_a_low_resolution_are_reported() {
    let mut picture = plain(20, 10, RED);
    picture.preview_only = true;

    // 20 pixels on 4 mm are 127 dots per inch.
    let (composed, _) = draw(&page(vec![slot(3, rect(1.0, 1.0, 4.0, 2.0))]), &picture);

    let report = &composed.photos[0];
    assert_eq!(report.photo, 3);
    assert!(report.preview_only && report.low_dpi);
}

#[test]
fn a_photo_that_fails_is_reported_and_left_white() {
    let images = vec![slot(0, rect(1.0, 1.0, 4.0, 2.0)), slot(1, rect(10.0, 1.0, 4.0, 2.0))];

    let composed = compose(
        sheet(),
        &page(images),
        DPI,
        &mut |photo, _| {
            if photo == 0 {
                Err(ReducedPictureError::EditUnreadable)
            } else {
                Ok(plain(40, 20, RED))
            }
        },
        &|_| None,
        &CancelToken::new(),
    )
    .expect("compose");

    assert_eq!(composed.photos[0].failed, Some(ReducedPictureError::EditUnreadable));
    assert_eq!(composed.photos[1].failed, None);
    assert_eq!(at(&composed, 20, 15), WHITE);
    assert_eq!(at(&composed, 110, 15), bgr(RED));
}

#[test]
fn a_caption_is_written_inside_its_slot_and_a_cut_line_is_grey() {
    let page = Page {
        texts: vec![TextSlot {
            rect: rect(10.0, 10.0, 20.0, 5.0),
            role: TextRole::Caption(0),
            size_pt: 10.0,
            align: TextAlign::Center,
        }],
        lines: vec![Line {
            x1: 25.0,
            y1: 2.0,
            x2: 25.0,
            y2: 8.0,
        }],
        ..Page::default()
    };
    let long = "Ảnh chụp ở một nơi có tên rất dài ".repeat(4);

    for text in ["Ảnh 001", long.as_str()] {
        let composed = compose(
            sheet(),
            &page,
            DPI,
            &mut |_, _| Err(ReducedPictureError::Missing),
            &|role| (role == TextRole::Caption(0)).then(|| text.to_owned()),
            &CancelToken::new(),
        )
        .expect("compose");

        let inked: Vec<(i32, i32)> = (0..200)
            .flat_map(|y| (0..400).map(move |x| (x, y)))
            .filter(|&(x, y)| x != 250 && at(&composed, x, y) != WHITE)
            .collect();
        assert!(!inked.is_empty(), "{text}");
        assert!(
            inked
                .iter()
                .all(|&(x, y)| (100..300).contains(&x) && (100..150).contains(&y)),
            "{text}"
        );
        assert_eq!(at(&composed, 250, 50), [128, 128, 128]);
        assert_eq!(at(&composed, 249, 50), WHITE);
        assert_eq!(at(&composed, 251, 50), WHITE);
        assert_eq!(at(&composed, 250, 80), WHITE);
    }
}

/// The inked pixels of a page with only one 10 pt caption, in a slot from (100, 20) that is 200 pixels wide.
fn caption_ink(text: &str, align: TextAlign, height_mm: f64) -> Vec<(i32, i32)> {
    let page = Page {
        texts: vec![TextSlot {
            rect: rect(10.0, 2.0, 20.0, height_mm),
            role: TextRole::Caption(0),
            size_pt: 10.0,
            align,
        }],
        ..Page::default()
    };
    let composed = compose(
        sheet(),
        &page,
        DPI,
        &mut |_, _| Err(ReducedPictureError::Missing),
        &|_| Some(text.to_owned()),
        &CancelToken::new(),
    )
    .expect("compose");
    let inked: Vec<(i32, i32)> = (0..200)
        .flat_map(|y| (0..400).map(move |x| (x, y)))
        .filter(|&(x, y)| at(&composed, x, y) != WHITE)
        .collect();
    assert!(!inked.is_empty(), "{text}");
    inked
}

#[test]
fn a_long_caption_stays_on_one_line_and_ends_with_dots() {
    // Three lines would fit the slot.
    let long = "Ảnh chụp ở một nơi có tên rất dài ".repeat(4);

    let inked = caption_ink(&long, TextAlign::Left, 15.0);

    // A line is 42 pixels high, its baseline 34 pixels below its top.
    assert!(inked.iter().all(|&(_, y)| y < 20 + 46), "one line");
    let right = inked.iter().map(|&(x, _)| x).max().expect("ink");
    let end: Vec<i32> = inked
        .iter()
        .filter(|&&(x, _)| x > right - 10)
        .map(|&(_, y)| y)
        .collect();
    assert!(
        end.iter().all(|y| (45..=57).contains(y)),
        "only dots at the end: {end:?}"
    );
}

#[test]
fn a_caption_is_aligned_as_its_slot_says() {
    let span = |align| {
        let inked = caption_ink("Ảnh 001", align, 5.0);
        let xs = || inked.iter().map(|&(x, _)| x);
        (xs().min().expect("ink"), xs().max().expect("ink"))
    };

    let (left, right) = (span(TextAlign::Left), span(TextAlign::Right));

    assert!(left.0 < 115 && left.1 < 285, "{left:?}");
    assert!(right.0 > 115 && right.1 > 285, "{right:?}");
}

#[test]
fn a_cancel_between_photos_stops_the_page() {
    let images = vec![slot(0, rect(1.0, 1.0, 4.0, 2.0)), slot(1, rect(10.0, 1.0, 4.0, 2.0))];
    let cancel = CancelToken::new();
    let mut calls = 0;

    let composed = compose(
        sheet(),
        &page(images),
        DPI,
        &mut |_, _| {
            calls += 1;
            cancel.cancel();
            Ok(plain(40, 20, RED))
        },
        &|_| None,
        &cancel,
    );

    assert_eq!(composed.err(), Some(ComposeError::Canceled));
    assert_eq!(calls, 1);
}

#[test]
fn a_page_above_the_limit_names_the_largest_resolution() {
    let a4 = rect(0.0, 0.0, 210.0, 297.0);
    assert_eq!(page_pixels(a4, 300), Ok((2480, 3508)));
    assert_eq!(page_pixels(a4, 1114), Ok((9210, 13026)));
    assert_eq!(page_pixels(a4, 1115), Err(ComposeError::TooLarge { largest_dpi: 1114 }));

    let composed = compose(
        a4,
        &page(vec![slot(0, a4)]),
        3000,
        &mut |_, _| panic!("no picture is asked for a page that is refused"),
        &|_| None,
        &CancelToken::new(),
    );

    assert_eq!(composed.err(), Some(ComposeError::TooLarge { largest_dpi: 1114 }));
}
