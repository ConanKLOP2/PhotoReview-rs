//! Rust-only (no C# counterpart): page layouts of printing and photo books.
//!
//! All lengths are millimetres from the top left corner of the page as it is read (after turning it
//! for `landscape`). A photo is named by its index in the list given by the caller and described by
//! its aspect (width / height).

use std::fmt;

/// Page sizes are clamped to this range.
pub const MIN_PAGE_MM: f64 = 10.0;
pub const MAX_PAGE_MM: f64 = 2000.0;
/// The smallest width and height of a picture cell or of the printable area.
const MIN_CELL_MM: f64 = 1.0;
const CAPTION_PT: f64 = 8.0;
pub const MAX_CONTACT_COLUMNS: u32 = 12;
pub const MAX_CONTACT_ROWS: u32 = 12;
pub const MAX_CAPTION_LINES: u32 = 3;
/// Rounding slack of the "does it still fit" comparisons.
const SLACK: f64 = 1e-9;

/// A rectangle: millimetres on a page, or fractions of the source picture for a crop.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

/// The whole source picture.
pub const FULL_CROP: Rect = Rect {
    x: 0.0,
    y: 0.0,
    w: 1.0,
    h: 1.0,
};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Margins {
    pub left: f64,
    pub top: f64,
    pub right: f64,
    pub bottom: f64,
}

impl Margins {
    pub fn all(mm: f64) -> Self {
        Self {
            left: mm,
            top: mm,
            right: mm,
            bottom: mm,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaperSize {
    A3,
    A4,
    A5,
    Letter,
    R10x15,
    R13x18,
    R20x30,
    Square20,
    Square30,
}

impl PaperSize {
    pub const ALL: [PaperSize; 9] = [
        PaperSize::A3,
        PaperSize::A4,
        PaperSize::A5,
        PaperSize::Letter,
        PaperSize::R10x15,
        PaperSize::R13x18,
        PaperSize::R20x30,
        PaperSize::Square20,
        PaperSize::Square30,
    ];

    /// Width and height of the sheet held upright.
    pub fn size_mm(self) -> (f64, f64) {
        match self {
            PaperSize::A3 => (297.0, 420.0),
            PaperSize::A4 => (210.0, 297.0),
            PaperSize::A5 => (148.0, 210.0),
            PaperSize::Letter => (215.9, 279.4),
            PaperSize::R10x15 => (100.0, 150.0),
            PaperSize::R13x18 => (130.0, 180.0),
            PaperSize::R20x30 => (200.0, 300.0),
            PaperSize::Square20 => (200.0, 200.0),
            PaperSize::Square30 => (300.0, 300.0),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            PaperSize::A3 => "A3",
            PaperSize::A4 => "A4",
            PaperSize::A5 => "A5",
            PaperSize::Letter => "Letter",
            PaperSize::R10x15 => "10x15",
            PaperSize::R13x18 => "13x18",
            PaperSize::R20x30 => "20x30",
            PaperSize::Square20 => "20x20",
            PaperSize::Square30 => "30x30",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PageSpec {
    /// The sheet held upright; `landscape` swaps the two.
    pub width: f64,
    pub height: f64,
    pub landscape: bool,
    /// Margins of the page as it is read.
    pub margins: Margins,
    /// Space between neighbouring pictures.
    pub gutter: f64,
}

/// A length that came from outside: NaN and negatives become 0, huge values are capped.
fn length(mm: f64) -> f64 {
    if mm.is_nan() { 0.0 } else { mm.clamp(0.0, MAX_PAGE_MM) }
}

impl PageSpec {
    /// An upright sheet with 5 mm margins and a 2 mm gutter.
    pub fn new(paper: PaperSize) -> Self {
        let (width, height) = paper.size_mm();
        Self {
            width,
            height,
            landscape: false,
            margins: Margins::all(5.0),
            gutter: 2.0,
        }
    }

    /// The whole page as it is read.
    pub fn sheet(&self) -> Result<Rect, LayoutError> {
        if self.width.is_nan() || self.height.is_nan() {
            return Err(LayoutError::BadPage);
        }
        let width = self.width.clamp(MIN_PAGE_MM, MAX_PAGE_MM);
        let height = self.height.clamp(MIN_PAGE_MM, MAX_PAGE_MM);
        let (w, h) = if self.landscape {
            (height, width)
        } else {
            (width, height)
        };
        Ok(Rect { x: 0.0, y: 0.0, w, h })
    }

    /// The page minus its margins.
    pub fn content(&self) -> Result<Rect, LayoutError> {
        let sheet = self.sheet()?;
        let (left, top) = (length(self.margins.left), length(self.margins.top));
        let w = sheet.w - left - length(self.margins.right);
        let h = sheet.h - top - length(self.margins.bottom);
        if w < MIN_CELL_MM || h < MIN_CELL_MM {
            return Err(LayoutError::MarginsTooLarge);
        }
        Ok(Rect { x: left, y: top, w, h })
    }

    /// Widens the margins so nothing lands outside what the printer can reach (`printable`, on the
    /// page as it is read). An unusable rectangle changes nothing.
    pub fn within(&self, printable: Rect) -> Result<PageSpec, LayoutError> {
        let sheet = self.sheet()?;
        let Rect { x, y, w, h } = printable;
        if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
            return Ok(*self);
        }
        let margins = Margins {
            left: length(self.margins.left).max(length(x)),
            top: length(self.margins.top).max(length(y)),
            right: length(self.margins.right).max(length(sheet.w - x - w)),
            bottom: length(self.margins.bottom).max(length(sheet.h - y - h)),
        };
        Ok(PageSpec { margins, ..*self })
    }

    fn paper_name(&self) -> String {
        let near = |a: f64, b: f64| (a - b).abs() < 0.5;
        let (short, long) = (self.width.min(self.height), self.width.max(self.height));
        PaperSize::ALL
            .iter()
            .find(|paper| {
                let (w, h) = paper.size_mm();
                near(w, short) && near(h, long)
            })
            .map_or_else(
                || format!("{short:.0} x {long:.0} mm"),
                |paper| paper.name().to_string(),
            )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// The page size is not a number.
    BadPage,
    MarginsTooLarge,
    NoPhotos,
    /// The package does not fit the named paper inside its margins.
    PackageDoesNotFit {
        paper: String,
    },
    /// A book page names no photo, too many for its template, or one that is not in the list.
    BadBookPage,
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LayoutError::BadPage => f.write_str("the page size is not a number"),
            LayoutError::MarginsTooLarge => f.write_str("the margins leave no room on the page"),
            LayoutError::NoPhotos => f.write_str("there are no photos to lay out"),
            LayoutError::PackageDoesNotFit { paper } => {
                write!(f, "the prints do not fit on {paper}")
            }
            LayoutError::BadBookPage => f.write_str("a book page does not match the photos"),
        }
    }
}

impl std::error::Error for LayoutError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// The whole photo, smaller than the cell on one side.
    Fit,
    /// The whole cell, the photo cropped around its centre.
    Fill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackagePreset {
    TwoOf13x18,
    FourOf9x13,
    EightOf6x9,
    Id35x45,
    Id40x60,
}

impl PackagePreset {
    pub const ALL: [PackagePreset; 5] = [
        PackagePreset::TwoOf13x18,
        PackagePreset::FourOf9x13,
        PackagePreset::EightOf6x9,
        PackagePreset::Id35x45,
        PackagePreset::Id40x60,
    ];

    /// Size of one print, held upright.
    pub fn print_mm(self) -> (f64, f64) {
        match self {
            PackagePreset::TwoOf13x18 => (130.0, 180.0),
            PackagePreset::FourOf9x13 => (90.0, 130.0),
            PackagePreset::EightOf6x9 => (60.0, 90.0),
            PackagePreset::Id35x45 => (35.0, 45.0),
            PackagePreset::Id40x60 => (40.0, 60.0),
        }
    }

    /// The number of prints of a picture package; an ID sheet takes as many as fit (`None`).
    pub fn copies(self) -> Option<u32> {
        match self {
            PackagePreset::TwoOf13x18 => Some(2),
            PackagePreset::FourOf9x13 => Some(4),
            PackagePreset::EightOf6x9 => Some(8),
            PackagePreset::Id35x45 | PackagePreset::Id40x60 => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layout {
    /// One photo a page.
    Single { fit: Fit, turn_to_page: bool },
    /// A grid of photos, each fitted, with room for captions below.
    Contact {
        columns: u32,
        rows: u32,
        caption_lines: u32,
    },
    /// One sheet of copies for each photo.
    Package { preset: PackagePreset },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageSlot {
    /// Index of the photo in the list of the caller.
    pub photo: usize,
    /// Where the picture lands on the page.
    pub rect: Rect,
    /// The part of the unturned source that is drawn, as fractions of its width and height.
    pub crop: Rect,
    /// The cropped picture is turned 90 degrees before it is drawn.
    pub quarter_turn: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextRole {
    Caption(usize),
    Title,
    PageNumber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSlot {
    pub rect: Rect,
    pub role: TextRole,
    pub size_pt: f64,
    pub align: TextAlign,
}

/// A cut line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub images: Vec<ImageSlot>,
    pub texts: Vec<TextSlot>,
    pub lines: Vec<Line>,
}

/// Dots per inch of the source pixels a slot prints; 0 for an empty slot. Callers warn below 150.
pub fn effective_dpi(slot: &ImageSlot, pixel_width: u32, pixel_height: u32) -> f64 {
    let (w, h) = if slot.quarter_turn {
        (slot.rect.h, slot.rect.w)
    } else {
        (slot.rect.w, slot.rect.h)
    };
    if w <= 0.0 || h <= 0.0 {
        return 0.0;
    }
    let across = slot.crop.w * f64::from(pixel_width) / (w / 25.4);
    let down = slot.crop.h * f64::from(pixel_height) / (h / 25.4);
    across.min(down)
}

/// An aspect from a file header; anything unusable counts as a square.
pub(super) fn sane_aspect(aspect: f64) -> f64 {
    if aspect.is_finite() && aspect > 0.0 {
        aspect.clamp(0.01, 100.0)
    } else {
        1.0
    }
}

/// One is wide and the other tall; a square goes with both.
fn across_each_other(a: f64, b: f64) -> bool {
    (a > 1.0 && b < 1.0) || (a < 1.0 && b > 1.0)
}

/// Puts a photo into a cell.
pub(super) fn place(photo: usize, aspect: f64, cell: Rect, fit: Fit, turn: bool) -> ImageSlot {
    let aspect = sane_aspect(aspect);
    let shown = if turn { 1.0 / aspect } else { aspect };
    let cell_aspect = cell.w / cell.h;
    let mut rect = cell;
    let mut crop = FULL_CROP;
    match fit {
        Fit::Fit => {
            if shown > cell_aspect {
                rect.h = cell.w / shown;
                rect.y += (cell.h - rect.h) / 2.0;
            } else {
                rect.w = cell.h * shown;
                rect.x += (cell.w - rect.w) / 2.0;
            }
        }
        Fit::Fill => {
            let wanted = if turn { 1.0 / cell_aspect } else { cell_aspect };
            if aspect > wanted {
                crop.w = wanted / aspect;
                crop.x = (1.0 - crop.w) / 2.0;
            } else {
                crop.h = aspect / wanted;
                crop.y = (1.0 - crop.h) / 2.0;
            }
        }
    }
    ImageSlot {
        photo,
        rect,
        crop,
        quarter_turn: turn,
    }
}

/// `columns` x `rows` equal cells, row by row. The gutter shrinks before a cell gets too small.
pub(super) fn grid(area: Rect, columns: u32, rows: u32, gutter: f64) -> Result<Vec<Rect>, LayoutError> {
    let split = |size: f64, count: u32| -> Result<(f64, f64), LayoutError> {
        let cells = f64::from(count);
        if size < cells * MIN_CELL_MM {
            return Err(LayoutError::MarginsTooLarge);
        }
        let gap = if count > 1 {
            length(gutter).min((size - cells * MIN_CELL_MM) / (cells - 1.0))
        } else {
            0.0
        };
        Ok(((size - gap * (cells - 1.0)) / cells, gap))
    };
    let (w, gap_x) = split(area.w, columns)?;
    let (h, gap_y) = split(area.h, rows)?;
    Ok((0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| Rect {
                x: area.x + f64::from(column) * (w + gap_x),
                y: area.y + f64::from(row) * (h + gap_y),
                w,
                h,
            })
        })
        .collect())
}

/// Height of one line of text.
pub(super) fn line_height_mm(size_pt: f64) -> f64 {
    size_pt * 25.4 / 72.0 * 1.2
}

/// Lays `aspects.len()` photos out; every photo appears once (a package: on its own sheet).
pub fn arrange(spec: &PageSpec, layout: Layout, aspects: &[f64]) -> Result<Vec<Page>, LayoutError> {
    let area = spec.content()?;
    if aspects.is_empty() {
        return Err(LayoutError::NoPhotos);
    }
    match layout {
        Layout::Single { fit, turn_to_page } => Ok(aspects
            .iter()
            .enumerate()
            .map(|(photo, &aspect)| {
                let turn = turn_to_page && across_each_other(sane_aspect(aspect), area.w / area.h);
                Page {
                    images: vec![place(photo, aspect, area, fit, turn)],
                    ..Page::default()
                }
            })
            .collect()),
        Layout::Contact {
            columns,
            rows,
            caption_lines,
        } => contact(spec, area, columns, rows, caption_lines, aspects),
        Layout::Package { preset } => package(spec, area, preset, aspects),
    }
}

fn contact(
    spec: &PageSpec,
    area: Rect,
    columns: u32,
    rows: u32,
    caption_lines: u32,
    aspects: &[f64],
) -> Result<Vec<Page>, LayoutError> {
    let cells = grid(
        area,
        columns.clamp(1, MAX_CONTACT_COLUMNS),
        rows.clamp(1, MAX_CONTACT_ROWS),
        spec.gutter,
    )?;
    let line = line_height_mm(CAPTION_PT);
    let cell_height = cells.first().map_or(0.0, |cell| cell.h);
    // A small cell gets fewer lines rather than no picture.
    let lines = (0..=caption_lines.min(MAX_CAPTION_LINES))
        .rev()
        .find(|&n| f64::from(n) * line <= cell_height - MIN_CELL_MM)
        .unwrap_or(0);
    let caption = f64::from(lines) * line;
    Ok(aspects
        .chunks(cells.len().max(1))
        .enumerate()
        .map(|(number, chunk)| {
            let mut page = Page::default();
            for (at, (&aspect, cell)) in chunk.iter().zip(&cells).enumerate() {
                let photo = number * cells.len() + at;
                let picture = Rect {
                    h: cell.h - caption,
                    ..*cell
                };
                page.images.push(place(photo, aspect, picture, Fit::Fit, false));
                if lines > 0 {
                    page.texts.push(TextSlot {
                        rect: Rect {
                            y: cell.y + picture.h,
                            h: caption,
                            ..*cell
                        },
                        role: TextRole::Caption(photo),
                        size_pt: CAPTION_PT,
                        align: TextAlign::Center,
                    });
                }
            }
            page
        })
        .collect())
}

/// The grid of prints on one sheet.
#[derive(Debug, Clone, Copy)]
struct Sheet {
    columns: u32,
    rows: u32,
    /// The prints lie on their side.
    turned: bool,
}

/// How many prints of `size` fit side by side in `room`.
fn how_many(room: f64, size: f64, gap: f64) -> u32 {
    // The float to integer cast saturates; `room` is at most MAX_PAGE_MM.
    ((room + gap + SLACK) / (size + gap)).floor() as u32
}

/// `print` is the upright size of one print. The upright way wins a tie.
fn fit_prints(area: Rect, print: (f64, f64), gap: f64, copies: Option<u32>) -> Option<Sheet> {
    let ways = [(false, print.0, print.1), (true, print.1, print.0)];
    match copies {
        Some(copies) => ways.iter().find_map(|&(turned, w, h)| {
            let (across, down) = (how_many(area.w, w, gap), how_many(area.h, h, gap));
            (1..=copies)
                .filter(|columns| copies % columns == 0)
                .find(|&columns| columns <= across && copies / columns <= down)
                .map(|columns| Sheet {
                    columns,
                    rows: copies / columns,
                    turned,
                })
        }),
        None => {
            let [upright, turned] = ways.map(|(turned, w, h)| Sheet {
                columns: how_many(area.w, w, gap),
                rows: how_many(area.h, h, gap),
                turned,
            });
            let count = |s: Sheet| s.columns.saturating_mul(s.rows);
            let best = if count(turned) > count(upright) {
                turned
            } else {
                upright
            };
            (count(best) > 0).then_some(best)
        }
    }
}

fn package(spec: &PageSpec, area: Rect, preset: PackagePreset, aspects: &[f64]) -> Result<Vec<Page>, LayoutError> {
    let print = preset.print_mm();
    let gap = length(spec.gutter);
    let Some(sheet) = fit_prints(area, print, gap, preset.copies()) else {
        return Err(LayoutError::PackageDoesNotFit {
            paper: spec.paper_name(),
        });
    };
    let (w, h) = if sheet.turned { (print.1, print.0) } else { print };
    let span = |count: u32, size: f64| f64::from(count) * (size + gap) - gap;
    let (grid_w, grid_h) = (span(sheet.columns, w), span(sheet.rows, h));
    let left = area.x + ((area.w - grid_w) / 2.0).max(0.0);
    let top = area.y + ((area.h - grid_h) / 2.0).max(0.0);

    // The edges of the prints; touching prints share one.
    let edges = |start: f64, count: u32, size: f64| {
        let mut edges = Vec::new();
        for at in 0..count {
            let edge = start + f64::from(at) * (size + gap);
            if at == 0 || gap > 0.0 {
                edges.push(edge);
            }
            edges.push(edge + size);
        }
        edges
    };
    let mut lines: Vec<Line> = edges(left, sheet.columns, w)
        .into_iter()
        .map(|x| Line {
            x1: x,
            y1: top,
            x2: x,
            y2: top + grid_h,
        })
        .collect();
    lines.extend(edges(top, sheet.rows, h).into_iter().map(|y| Line {
        x1: left,
        y1: y,
        x2: left + grid_w,
        y2: y,
    }));

    Ok(aspects
        .iter()
        .enumerate()
        .map(|(photo, &aspect)| {
            // An ID photo stays upright in its print; other prints follow the shape of the photo.
            let turn = match preset.copies() {
                Some(_) => across_each_other(sane_aspect(aspect), w / h),
                None => sheet.turned,
            };
            let images = (0..sheet.rows)
                .flat_map(|row| (0..sheet.columns).map(move |column| (column, row)))
                .map(|(column, row)| {
                    let cell = Rect {
                        x: left + f64::from(column) * (w + gap),
                        y: top + f64::from(row) * (h + gap),
                        w,
                        h,
                    };
                    place(photo, aspect, cell, Fit::Fill, turn)
                })
                .collect();
            Page {
                images,
                texts: Vec::new(),
                lines: lines.clone(),
            }
        })
        .collect())
}
