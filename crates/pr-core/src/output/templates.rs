//! Rust-only (no C# counterpart): templates of printing and photo books.

use super::layout::{
    Fit, LayoutError, Page, PageSpec, Rect, TextAlign, TextRole, TextSlot, grid, line_height_mm, place, sane_aspect,
};

const TITLE_PT: f64 = 28.0;
const TITLE_LINES: f64 = 2.0;
const NUMBER_PT: f64 = 9.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Template {
    /// A photo with the title below.
    Cover,
    /// One photo over the whole page, margins included.
    FullBleed,
    /// One photo inside the margins.
    One,
    Two,
    Four,
}

impl Template {
    pub fn capacity(self) -> usize {
        match self {
            Template::Cover | Template::FullBleed | Template::One => 1,
            Template::Two => 2,
            Template::Four => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BookStyle {
    Mixed,
    One,
    Two,
    Four,
}

/// One page of a book before it is laid out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookPage {
    pub template: Template,
    /// Indices into the photo list of the caller.
    pub photos: Vec<usize>,
}

/// Spreads the photos over content pages, in their order. A lone last photo gets the one-photo page.
///
/// `Mixed` puts two portraits side by side; landscapes take turns: one alone, then two stacked.
pub fn assign(aspects: &[f64], style: BookStyle) -> Vec<BookPage> {
    let portrait = |at: usize| aspects.get(at).is_some_and(|&a| sane_aspect(a) < 1.0);
    let landscape = |at: usize| aspects.get(at).is_some_and(|&a| sane_aspect(a) > 1.0);
    let mut pages = Vec::new();
    let mut next = 0;
    let mut stack_landscapes = false;
    while next < aspects.len() {
        let left = aspects.len() - next;
        let take = match style {
            BookStyle::One => 1,
            BookStyle::Two => left.min(2),
            BookStyle::Four => match left {
                1 => 1,
                2 | 3 => 2,
                _ => 4,
            },
            BookStyle::Mixed => {
                if portrait(next) && portrait(next + 1) {
                    2
                } else if landscape(next) {
                    let pair = stack_landscapes && landscape(next + 1);
                    stack_landscapes = !pair;
                    if pair { 2 } else { 1 }
                } else {
                    1
                }
            }
        };
        let template = match take {
            1 => Template::One,
            2 => Template::Two,
            _ => Template::Four,
        };
        pages.push(BookPage {
            template,
            photos: (next..next + take).collect(),
        });
        next += take;
    }
    pages
}

/// Lays the pages of a book out. `One`, `Two` and `Four` keep a line for the page number.
pub fn compose(spec: &PageSpec, aspects: &[f64], pages: &[BookPage]) -> Result<Vec<Page>, LayoutError> {
    let sheet = spec.sheet()?;
    let content = spec.content()?;
    if aspects.is_empty() || pages.is_empty() {
        return Err(LayoutError::NoPhotos);
    }
    pages
        .iter()
        .map(|page| compose_page(spec, sheet, content, aspects, page))
        .collect()
}

/// Cuts a band for text off the bottom of `area`, at most half of it.
fn split_bottom(area: Rect, wanted: f64) -> (Rect, Rect) {
    let band = wanted.min(area.h / 2.0);
    let above = Rect {
        h: area.h - band,
        ..area
    };
    let below = Rect {
        y: area.y + above.h,
        h: band,
        ..area
    };
    (above, below)
}

fn compose_page(
    spec: &PageSpec,
    sheet: Rect,
    content: Rect,
    aspects: &[f64],
    page: &BookPage,
) -> Result<Page, LayoutError> {
    let count = page.photos.len();
    if count == 0 || count > page.template.capacity() {
        return Err(LayoutError::BadBookPage);
    }
    let photos = page
        .photos
        .iter()
        .map(|&photo| {
            aspects
                .get(photo)
                .map(|&aspect| (photo, sane_aspect(aspect)))
                .ok_or(LayoutError::BadBookPage)
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut texts = Vec::new();
    let (cells, fit) = match page.template {
        Template::FullBleed => (vec![sheet], Fit::Fill),
        Template::Cover => {
            let (picture, title) = split_bottom(content, TITLE_LINES * line_height_mm(TITLE_PT));
            texts.push(TextSlot {
                rect: title,
                role: TextRole::Title,
                size_pt: TITLE_PT,
                align: TextAlign::Center,
            });
            (vec![picture], Fit::Fit)
        }
        Template::One | Template::Two | Template::Four => {
            let (area, number) = split_bottom(content, line_height_mm(NUMBER_PT));
            texts.push(TextSlot {
                rect: number,
                role: TextRole::PageNumber,
                size_pt: NUMBER_PT,
                align: TextAlign::Center,
            });
            let cells = match page.template {
                Template::Two => {
                    let portraits = photos.iter().all(|&(_, a)| a < 1.0);
                    let landscapes = photos.iter().all(|&(_, a)| a > 1.0);
                    // A mixed pair splits the longer side of the page.
                    let side_by_side = portraits || (!landscapes && area.w > area.h);
                    let (columns, rows) = if side_by_side { (2, 1) } else { (1, 2) };
                    grid(area, columns, rows, spec.gutter)?
                }
                Template::Four => grid(area, 2, 2, spec.gutter)?,
                _ => vec![area],
            };
            (cells, Fit::Fit)
        }
    };
    let images = photos
        .into_iter()
        .zip(cells)
        .map(|((photo, aspect), cell)| place(photo, aspect, cell, fit, false))
        .collect();
    Ok(Page {
        images,
        texts,
        lines: Vec::new(),
    })
}
