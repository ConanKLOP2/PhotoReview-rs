//! The page engine of printing and photo books (Rust only).

use pr_core::output::layout::{
    FULL_CROP, Fit, ImageSlot, Layout, LayoutError, MAX_PAGE_MM, Margins, PackagePreset, Page, PageSpec, PaperSize,
    Rect, TextRole, arrange, effective_dpi,
};
use pr_core::output::templates::{BookPage, BookStyle, Template, assign, compose};

const ASPECTS: [f64; 8] = [1.5, 0.667, 0.75, 1.333, 1.0, 3.0, 0.2, f64::NAN];
const EPS: f64 = 1e-6;

fn inside(inner: Rect, outer: Rect) -> bool {
    inner.x >= outer.x - EPS
        && inner.y >= outer.y - EPS
        && inner.x + inner.w <= outer.x + outer.w + EPS
        && inner.y + inner.h <= outer.y + outer.h + EPS
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x + a.w > b.x + EPS && b.x + b.w > a.x + EPS && a.y + a.h > b.y + EPS && b.y + b.h > a.y + EPS
}

/// The cropped (and maybe turned) source has the shape of the slot.
fn assert_shape(slot: &ImageSlot, aspects: &[f64]) {
    let a = aspects[slot.photo];
    let a = if a.is_finite() { a } else { 1.0 };
    let cropped = slot.crop.w * a / slot.crop.h;
    let shown = if slot.quarter_turn { 1.0 / cropped } else { cropped };
    let wanted = slot.rect.w / slot.rect.h;
    assert!((shown / wanted - 1.0).abs() < EPS, "{slot:?}");
    assert!(inside(slot.crop, FULL_CROP), "{slot:?}");
    // Every crop is taken around the centre of the source.
    assert!((slot.crop.x * 2.0 + slot.crop.w - 1.0).abs() < EPS, "{slot:?}");
    assert!((slot.crop.y * 2.0 + slot.crop.h - 1.0).abs() < EPS, "{slot:?}");
}

/// Every edge of every print has a cut line along its whole length.
fn assert_cut_edges(page: &Page) {
    for slot in &page.images {
        let r = slot.rect;
        for x in [r.x, r.x + r.w] {
            assert!(
                page.lines
                    .iter()
                    .any(|l| l.x1 == l.x2 && (l.x1 - x).abs() < EPS && l.y1 <= r.y + EPS && l.y2 >= r.y + r.h - EPS),
                "no vertical cut at {x} for {r:?}"
            );
        }
        for y in [r.y, r.y + r.h] {
            assert!(
                page.lines
                    .iter()
                    .any(|l| l.y1 == l.y2 && (l.y1 - y).abs() < EPS && l.x1 <= r.x + EPS && l.x2 >= r.x + r.w - EPS),
                "no horizontal cut at {y} for {r:?}"
            );
        }
    }
}

fn assert_page(page: &Page, area: Rect, aspects: &[f64]) {
    let mut rects = Vec::new();
    for slot in &page.images {
        assert_shape(slot, aspects);
        rects.push(slot.rect);
    }
    rects.extend(page.texts.iter().map(|text| text.rect));
    for (at, &rect) in rects.iter().enumerate() {
        assert!(inside(rect, area), "{rect:?} outside {area:?}");
        assert!(rect.w > 0.0 && rect.h > 0.0, "{rect:?}");
        for &other in &rects[at + 1..] {
            assert!(!overlap(rect, other), "{rect:?} overlaps {other:?}");
        }
    }
}

fn photos_of(pages: &[Page]) -> Vec<usize> {
    pages
        .iter()
        .flat_map(|page| page.images.iter().map(|slot| slot.photo))
        .collect()
}

fn specs() -> Vec<PageSpec> {
    PaperSize::ALL
        .iter()
        .flat_map(|&paper| {
            [false, true].map(|landscape| PageSpec {
                landscape,
                ..PageSpec::new(paper)
            })
        })
        .collect()
}

#[test]
fn single_and_contact_keep_every_photo_once_inside_the_margins() {
    let mut layouts = Vec::new();
    for fit in [Fit::Fit, Fit::Fill] {
        for turn_to_page in [false, true] {
            layouts.push(Layout::Single { fit, turn_to_page });
        }
    }
    for (columns, rows, caption_lines) in [(1, 1, 0), (3, 4, 2), (12, 12, 3), (0, 99, 9)] {
        layouts.push(Layout::Contact {
            columns,
            rows,
            caption_lines,
        });
    }
    for spec in specs() {
        let area = spec.content().unwrap();
        for &layout in &layouts {
            let pages = arrange(&spec, layout, &ASPECTS).unwrap();
            for page in &pages {
                assert_page(page, area, &ASPECTS);
            }
            assert_eq!(photos_of(&pages), (0..ASPECTS.len()).collect::<Vec<_>>());
            assert_eq!(arrange(&spec, layout, &ASPECTS).unwrap(), pages);
        }
    }
}

#[test]
fn contact_captions_name_their_photo_and_sit_below_it() {
    let spec = PageSpec::new(PaperSize::A4);
    let layout = Layout::Contact {
        columns: 2,
        rows: 2,
        caption_lines: 1,
    };
    let pages = arrange(&spec, layout, &ASPECTS).unwrap();
    assert_eq!(pages.len(), 2);
    for page in &pages {
        assert_eq!(page.texts.len(), page.images.len());
        for (slot, text) in page.images.iter().zip(&page.texts) {
            assert_eq!(text.role, TextRole::Caption(slot.photo));
            assert!(text.rect.y >= slot.rect.y + slot.rect.h - EPS);
        }
    }
}

#[test]
fn every_package_against_every_paper() {
    // Prints per sheet in the order of PackagePreset::ALL; 0 = does not fit.
    // Computed with 5 mm margins and a 2 mm gutter.
    let expected = [
        (PaperSize::A3, [2, 4, 8, 66, 36]),
        (PaperSize::A4, [2, 4, 8, 30, 18]),
        (PaperSize::A5, [0, 0, 0, 12, 9]),
        (PaperSize::Letter, [2, 4, 8, 28, 18]),
        (PaperSize::R10x15, [0, 0, 0, 6, 4]),
        (PaperSize::R13x18, [0, 0, 0, 9, 4]),
        (PaperSize::R20x30, [2, 4, 8, 30, 18]),
        (PaperSize::Square20, [0, 0, 0, 20, 12]),
        (PaperSize::Square30, [2, 4, 8, 42, 24]),
    ];
    let aspects = [1.5, 0.667];
    for (paper, counts) in expected {
        for landscape in [false, true] {
            let spec = PageSpec {
                landscape,
                ..PageSpec::new(paper)
            };
            let area = spec.content().unwrap();
            for (preset, count) in PackagePreset::ALL.into_iter().zip(counts) {
                let result = arrange(&spec, Layout::Package { preset }, &aspects);
                if count == 0 {
                    assert_eq!(
                        result,
                        Err(LayoutError::PackageDoesNotFit {
                            paper: paper.name().to_string()
                        }),
                        "{paper:?} {preset:?}"
                    );
                    continue;
                }
                let pages = result.unwrap();
                assert_eq!(pages.len(), aspects.len());
                let (w, h) = preset.print_mm();
                for (photo, page) in pages.iter().enumerate() {
                    assert_page(page, area, &aspects);
                    assert_eq!(page.images.len(), count, "{paper:?} {preset:?}");
                    for slot in &page.images {
                        assert_eq!(slot.photo, photo);
                        let r = slot.rect;
                        assert!(
                            (r.w == w && r.h == h) || (r.w == h && r.h == w),
                            "{paper:?} {preset:?} {r:?}"
                        );
                    }
                    assert_cut_edges(page);
                    // A cut line never crosses a print.
                    for line in &page.lines {
                        for slot in &page.images {
                            let r = slot.rect;
                            let across = if line.x1 == line.x2 {
                                line.x1 > r.x + EPS && line.x1 < r.x + r.w - EPS
                            } else {
                                line.y1 > r.y + EPS && line.y1 < r.y + r.h - EPS
                            };
                            assert!(!across, "{line:?} crosses {r:?}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn touching_prints_share_one_cut_line() {
    let spec = PageSpec {
        gutter: 0.0,
        ..PageSpec::new(PaperSize::A4)
    };
    // Both sheets lie on their side: 4 x 8 and 3 x 7 prints in 200 x 287 mm.
    for (preset, columns, rows) in [(PackagePreset::Id35x45, 4, 8), (PackagePreset::Id40x60, 3, 7)] {
        let pages = arrange(&spec, Layout::Package { preset }, &[1.5]).unwrap();
        let page = &pages[0];
        assert_page(page, spec.content().unwrap(), &[1.5]);
        assert_eq!(page.images.len(), columns * rows);
        assert_cut_edges(page);
        assert_eq!(page.lines.iter().filter(|l| l.x1 == l.x2).count(), columns + 1);
        assert_eq!(page.lines.iter().filter(|l| l.y1 == l.y2).count(), rows + 1);
    }
}

#[test]
fn each_margin_keeps_its_own_side() {
    let spec = PageSpec {
        margins: Margins {
            left: 7.0,
            top: 11.0,
            right: 13.0,
            bottom: 17.0,
        },
        ..PageSpec::new(PaperSize::A4)
    };
    let area = Rect {
        x: 7.0,
        y: 11.0,
        w: 190.0,
        h: 269.0,
    };
    assert_eq!(spec.content().unwrap(), area);
    let layouts = [
        Layout::Single {
            fit: Fit::Fill,
            turn_to_page: false,
        },
        Layout::Contact {
            columns: 3,
            rows: 4,
            caption_lines: 2,
        },
        Layout::Package {
            preset: PackagePreset::Id35x45,
        },
    ];
    for layout in layouts {
        for page in &arrange(&spec, layout, &ASPECTS).unwrap() {
            assert_page(page, area, &ASPECTS);
        }
    }
    let spread = assign(&ASPECTS, BookStyle::Mixed);
    for page in &compose(&spec, &ASPECTS, &spread).unwrap() {
        assert_page(page, area, &ASPECTS);
    }
}

#[test]
fn a_single_photo_turns_to_the_page_only_when_asked() {
    let spec = PageSpec::new(PaperSize::A4);
    let turned = |turn_to_page, aspect| {
        let layout = Layout::Single {
            fit: Fit::Fit,
            turn_to_page,
        };
        arrange(&spec, layout, &[aspect]).unwrap()[0].images[0].quarter_turn
    };
    assert!(turned(true, 1.5));
    assert!(!turned(true, 0.667));
    assert!(!turned(true, 1.0));
    assert!(!turned(false, 1.5));
}

#[test]
fn unusable_input_is_an_error_not_a_panic() {
    let single = Layout::Single {
        fit: Fit::Fill,
        turn_to_page: false,
    };
    let a4 = PageSpec::new(PaperSize::A4);
    assert_eq!(arrange(&a4, single, &[]), Err(LayoutError::NoPhotos));
    for margin in [200.0, f64::INFINITY, 1e300] {
        let spec = PageSpec {
            margins: Margins::all(margin),
            ..a4
        };
        assert_eq!(arrange(&spec, single, &ASPECTS), Err(LayoutError::MarginsTooLarge));
    }
    let spec = PageSpec { width: f64::NAN, ..a4 };
    assert_eq!(arrange(&spec, single, &ASPECTS), Err(LayoutError::BadPage));

    let spec = PageSpec {
        width: 1e300,
        height: f64::INFINITY,
        margins: Margins::all(f64::NAN),
        gutter: f64::INFINITY,
        ..a4
    };
    let sheet = spec.sheet().unwrap();
    assert_eq!((sheet.w, sheet.h), (MAX_PAGE_MM, MAX_PAGE_MM));
    assert_eq!(spec.content().unwrap(), sheet);
    let contact = Layout::Contact {
        columns: 12,
        rows: 12,
        caption_lines: 0,
    };
    for page in arrange(&spec, contact, &[f64::INFINITY, -1.0, 0.0, 1e300]).unwrap() {
        for slot in page.images {
            assert!(inside(slot.rect, sheet), "{slot:?}");
        }
    }
}

#[test]
fn margins_grow_to_the_printable_area() {
    let spec = PageSpec::new(PaperSize::A4);
    let printable = Rect {
        x: 7.0,
        y: 3.0,
        w: 190.0,
        h: 290.0,
    };
    let clamped = spec.within(printable).unwrap();
    assert_eq!(
        clamped.margins,
        Margins {
            left: 7.0,
            top: 5.0,
            right: 13.0,
            bottom: 5.0
        }
    );
    let unusable = Rect {
        w: f64::NAN,
        ..printable
    };
    assert_eq!(spec.within(unusable).unwrap(), spec);
}

#[test]
fn dpi_follows_the_turn() {
    let mut slot = ImageSlot {
        photo: 0,
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 101.6,
            h: 152.4,
        },
        crop: FULL_CROP,
        quarter_turn: false,
    };
    assert!((effective_dpi(&slot, 600, 900) - 150.0).abs() < EPS);
    // The weaker direction counts, whichever it is.
    assert!((effective_dpi(&slot, 600, 1200) - 150.0).abs() < EPS);
    assert!((effective_dpi(&slot, 900, 900) - 150.0).abs() < EPS);
    // Only the cropped pixels count.
    slot.crop = Rect {
        x: 0.25,
        y: 0.0,
        w: 0.5,
        h: 1.0,
    };
    assert!((effective_dpi(&slot, 1200, 1200) - 150.0).abs() < EPS);
    slot.crop = Rect {
        x: 0.0,
        y: 0.25,
        w: 1.0,
        h: 0.5,
    };
    assert!((effective_dpi(&slot, 1200, 1800) - 150.0).abs() < EPS);
    slot.crop = FULL_CROP;
    slot.rect.w = 152.4;
    slot.rect.h = 101.6;
    slot.quarter_turn = true;
    assert!((effective_dpi(&slot, 600, 900) - 150.0).abs() < EPS);
    slot.rect.w = 0.0;
    assert_eq!(effective_dpi(&slot, 600, 900), 0.0);
}

fn spread(pages: &[BookPage]) -> Vec<(Template, Vec<usize>)> {
    pages.iter().map(|page| (page.template, page.photos.clone())).collect()
}

#[test]
fn assign_keeps_the_order_and_pairs_by_shape() {
    let aspects = [0.7, 0.7, 1.5, 1.5, 1.5, 0.7];
    assert_eq!(
        spread(&assign(&aspects, BookStyle::Mixed)),
        [
            (Template::Two, vec![0, 1]),
            (Template::One, vec![2]),
            (Template::Two, vec![3, 4]),
            (Template::One, vec![5]),
        ]
    );
    assert_eq!(
        spread(&assign(&[1.0; 7], BookStyle::Four)),
        [
            (Template::Four, vec![0, 1, 2, 3]),
            (Template::Two, vec![4, 5]),
            (Template::One, vec![6]),
        ]
    );
    assert_eq!(
        spread(&assign(&[1.0; 3], BookStyle::Two)),
        [(Template::Two, vec![0, 1]), (Template::One, vec![2])]
    );
    assert_eq!(assign(&[1.0; 3], BookStyle::One).len(), 3);
    assert!(assign(&[], BookStyle::Mixed).is_empty());
}

#[test]
fn books_keep_every_photo_once_inside_the_margins() {
    let styles = [BookStyle::Mixed, BookStyle::One, BookStyle::Two, BookStyle::Four];
    for spec in specs() {
        let area = spec.content().unwrap();
        for style in styles {
            let spread = assign(&ASPECTS, style);
            let pages = compose(&spec, &ASPECTS, &spread).unwrap();
            for page in &pages {
                assert_page(page, area, &ASPECTS);
                assert!(page.texts.iter().any(|t| t.role == TextRole::PageNumber));
            }
            assert_eq!(photos_of(&pages), (0..ASPECTS.len()).collect::<Vec<_>>());
            assert_eq!(compose(&spec, &ASPECTS, &spread).unwrap(), pages);
        }
    }
}

#[test]
fn cover_bleed_and_pairs_are_placed_as_named() {
    let spec = PageSpec::new(PaperSize::A4);
    let page = |template, photos: &[usize]| BookPage {
        template,
        photos: photos.to_vec(),
    };
    let aspects = [0.7, 0.7, 1.5, 1.5];
    let pages = compose(
        &spec,
        &aspects,
        &[
            page(Template::Cover, &[0]),
            page(Template::FullBleed, &[1]),
            page(Template::Two, &[0, 1]),
            page(Template::Two, &[2, 3]),
        ],
    )
    .unwrap();
    let content = spec.content().unwrap();

    assert_page(&pages[0], content, &aspects);
    assert_eq!(pages[0].texts.len(), 1);
    assert_eq!(pages[0].texts[0].role, TextRole::Title);

    assert_eq!(pages[1].images[0].rect, spec.sheet().unwrap());
    assert!(pages[1].texts.is_empty());
    assert_shape(&pages[1].images[0], &aspects);

    let [left, right] = [pages[2].images[0].rect, pages[2].images[1].rect];
    assert!(left.x + left.w <= right.x && (left.y - right.y).abs() < EPS);
    let [top, bottom] = [pages[3].images[0].rect, pages[3].images[1].rect];
    assert!(top.y + top.h <= bottom.y && (top.x - bottom.x).abs() < EPS);
}

#[test]
fn a_book_page_that_does_not_match_is_refused() {
    let spec = PageSpec::new(PaperSize::A4);
    for photos in [vec![], vec![0, 1], vec![2]] {
        let pages = [BookPage {
            template: Template::One,
            photos,
        }];
        assert_eq!(compose(&spec, &[1.0, 1.0], &pages), Err(LayoutError::BadBookPage));
    }
    assert_eq!(compose(&spec, &[1.0], &[]), Err(LayoutError::NoPhotos));
}
