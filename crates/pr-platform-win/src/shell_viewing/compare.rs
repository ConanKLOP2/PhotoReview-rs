//! Port of `PhotoReview.Shell.Win32/Viewing/CompareLayer.cs`: the compare panel of the main window. [`layout`] is the pure geometry (DIP, origin at the client corner); [`draw`] paints the panel, the cell borders (2 to 4) and the uniform images; [`draw_grid`] is the N-cell form (Rust-only).
//! Images go through `pr_app::viewing::image_layer::try_draw` and the GPU cache, keyed by `PixelBuffer::id()`. UI thread only. C# `Math.Max`/`Math.Min` keep their .NET NaN semantics via the private `net_max`/`net_min`.

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::overlay::palette;
use pr_app::services::render::{DrawContext, GpuImageCache, RenderError};
use pr_app::theme::{self, Theme, ThemeMetrics};
use pr_app::viewing::image_layer::try_draw;
use pr_app::viewmodels::compare::CompareViewModel;
use pr_app::viewport::render_geometry::{ColorF, ImageInterpolation, color_from_rgb};
use pr_app::viewport::sync_view::{SyncCell, SyncView};
use pr_imaging::decode_types::DecodedImageView;
use pr_imaging::pixels::PixelBuffer;

/// C# `CompareSide`: `Left = 0`, `Right = 1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareSide {
    Left = 0,
    Right = 1,
}

/// C# `CompareFrame(PixelBuffer? Left, PixelBuffer? Right, bool LeftSelected, bool RightSelected)`: two images (`None` while loading) and the
/// selected cell. Borrowed: the frame lives for one `draw` call, the owner of the buffers is the view model / the composer.
#[derive(Debug, Clone, Copy)]
pub struct CompareFrame<'a> {
    pub left: Option<&'a PixelBuffer>,
    pub right: Option<&'a PixelBuffer>,
    pub left_selected: bool,
    pub right_selected: bool,
}

impl CompareFrame<'_> {
    /// No images, nothing selected (the `default(CompareFrame)` of C#).
    pub fn empty() -> CompareFrame<'static> {
        CompareFrame {
            left: None,
            right: None,
            left_selected: false,
            right_selected: false,
        }
    }

    /// The frame `ShellMainWindow.DrawPresentation` builds from the view model (C# `compare.LeftImage as PixelBuffer`, `IsLeftSelected`, ...):
    /// `left_image()` -> `DecodedImageView::platform_image().as_pixels()` (`None` for an opaque image), the two selection flags verbatim.
    pub fn from_view_model(compare: &CompareViewModel) -> CompareFrame<'_> {
        CompareFrame {
            left: compare
                .left_shown()
                .and_then(|image| image.platform_image().as_pixels())
                .map(AsRef::as_ref),
            right: compare
                .right_shown()
                .and_then(|image| image.platform_image().as_pixels())
                .map(AsRef::as_ref),
            left_selected: compare.is_left_selected(),
            right_selected: compare.is_right_selected(),
        }
    }
}

/// Rust-only (C5): the cells of a view of 2 to 4 photos, in reading order; the slice length is the cell count.
#[derive(Debug, Clone, Copy)]
pub struct GridFrame<'a> {
    pub images: &'a [Option<&'a PixelBuffer>],
    /// The highlighted cell; an index outside `images` highlights nothing.
    pub selected: Option<usize>,
}

/// C# `CompareLayer.Canvas` = `#101010`, opaque (classic); the iOS themes read `Dark.CompareCanvas`.
pub fn canvas() -> ColorF {
    canvas_in(theme::active())
}

/// [`canvas`] for an explicit theme.
pub fn canvas_in(theme: Theme) -> ColorF {
    palette::get_in(theme, "Dark.CompareCanvas").unwrap_or_else(|| color_from_rgb(0x10, 0x10, 0x10, 0xFF))
}

/// C# `CompareLayer.Selected` = `Brushes.LimeGreen` `#32CD32` (classic); the iOS themes read `Dark.CompareSelected` (the accent).
pub fn selected_color() -> ColorF {
    selected_color_in(theme::active())
}

/// [`selected_color`] for an explicit theme.
pub fn selected_color_in(theme: Theme) -> ColorF {
    palette::get_in(theme, "Dark.CompareSelected").unwrap_or_else(|| color_from_rgb(0x32, 0xCD, 0x32, 0xFF))
}

/// C# `CompareLayer.Unselected` = `#555555` (classic); the iOS themes read `Dark.CompareUnselected`.
pub fn unselected_color() -> ColorF {
    unselected_color_in(theme::active())
}

/// [`unselected_color`] for an explicit theme.
pub fn unselected_color_in(theme: Theme) -> ColorF {
    palette::get_in(theme, "Dark.CompareUnselected").unwrap_or_else(|| color_from_rgb(0x55, 0x55, 0x55, 0xFF))
}

/// Corner radii `(outer, inner)` of a compare cell border of size `border` in `theme`, DIP. `None` for `ClassicDark` (square frame of four fills).
/// iOS: the theme's `corner_radius` limited to a capsule of the cell; the inner radius is the outer one minus the border thickness.
pub fn border_radii_in(theme: Theme, border: RectD) -> Option<(f64, f64)> {
    if matches!(theme, Theme::ClassicDark) {
        return None;
    }
    let outer = ThemeMetrics::clamp_radius(
        theme::metrics::for_theme(theme).corner_radius,
        border.width,
        border.height,
    );
    Some((outer, (outer - layout::BORDER_THICKNESS).max(0.0)))
}

/// Corner radius of the compare panel fill in `theme`: `0` for `ClassicDark` (square), iOS the theme's `corner_radius` limited to the panel.
pub fn panel_radius_in(theme: Theme, panel: RectD) -> f64 {
    if matches!(theme, Theme::ClassicDark) {
        return 0.0;
    }
    ThemeMetrics::clamp_radius(
        theme::metrics::for_theme(theme).corner_radius,
        panel.width,
        panel.height,
    )
}

/// C# `CompareLayout` (static class, pure): the XAML layout of `ComparePanel` in DIP.
pub mod layout {
    use super::{CompareSide, PointD, RectD, SizeD};

    /// C# `PanelMargin` = `ComparePanel Margin="8"`.
    pub const PANEL_MARGIN: f64 = 8.0;
    /// Space kept free below the panel for a one-line status pill, so it does not cover the cell borders. Intentional divergence
    /// from C#, whose panel has the 8 DIP margin on every side. A taller status panel takes more ([`reserve_below`]).
    pub const PANEL_BOTTOM_MARGIN: f64 = 40.0;
    /// C# `CellMargin` = `CompareLeftBorder Margin="4"`.
    pub const CELL_MARGIN: f64 = 4.0;
    /// C# `BorderThickness` = 2.
    pub const BORDER_THICKNESS: f64 = 2.0;
    /// Rust-only (C5): the fewest cells of a multi-photo view.
    pub const MIN_CELLS: usize = 2;
    /// Rust-only (C5): the most cells of a multi-photo view.
    pub const MAX_CELLS: usize = 4;

    fn net_max(a: f64, b: f64) -> f64 {
        if a.is_nan() || b.is_nan() { f64::NAN } else { a.max(b) }
    }

    fn net_min(a: f64, b: f64) -> f64 {
        if a.is_nan() || b.is_nan() { f64::NAN } else { a.min(b) }
    }

    /// Rust-only: the room to leave below the panel for a status panel whose box starts at `status_top` (client DIP). No status
    /// panel: the normal 8 DIP margin. One line: [`PANEL_BOTTOM_MARGIN`]. Taller: down to its top edge (the 4 DIP cell margin is the
    /// gap), but never more than half of the client height, so the cells stay usable in a small window. The status panel is anchored to
    /// the client and does not depend on this layout, so there is no feedback.
    pub fn reserve_below(client_height: f64, status_top: Option<f64>) -> f64 {
        let Some(top) = status_top else {
            return PANEL_MARGIN;
        };
        let most = (client_height / 2.0).max(PANEL_BOTTOM_MARGIN);
        (client_height - top).clamp(PANEL_BOTTOM_MARGIN, most)
    }

    /// C# `Panel(client)`: `(8, 8, max(0, w - 16), max(0, h - 16))`; here the bottom margin is [`PANEL_BOTTOM_MARGIN`]: `max(0, h - 48)`.
    pub fn panel(client: SizeD) -> RectD {
        panel_above(client, PANEL_BOTTOM_MARGIN)
    }

    /// [`panel`] with `bottom` DIP free below it (see [`reserve_below`]).
    pub fn panel_above(client: SizeD, bottom: f64) -> RectD {
        RectD {
            x: PANEL_MARGIN,
            y: PANEL_MARGIN,
            width: net_max(0.0, client.width - (2.0 * PANEL_MARGIN)),
            height: net_max(0.0, client.height - PANEL_MARGIN - bottom),
        }
    }

    /// C# `Border(client, side)`: the panel split into two equal columns, each cell inset by 4 on every side (the outer box including the 2 DIP border).
    pub fn border(client: SizeD, side: CompareSide) -> RectD {
        border_above(client, side, PANEL_BOTTOM_MARGIN)
    }

    /// [`border`] for the panel of [`panel_above`]: cell 0 (left) or 1 (right) of [`cell_above`] with two cells.
    pub fn border_above(client: SizeD, side: CompareSide, bottom: f64) -> RectD {
        cell_above(client, MIN_CELLS, side as usize, bottom)
    }

    /// Rust-only (C5): `(columns, rows)` of `count` cells: 2 is 1x2, 3 is 1x3, 4 is 2x2; `None` for any other count.
    pub fn grid(count: usize) -> Option<(usize, usize)> {
        match count {
            2 => Some((2, 1)),
            3 => Some((3, 1)),
            4 => Some((2, 2)),
            _ => None,
        }
    }

    /// Rust-only (C5): the border box of cell `index` (reading order) of `count` cells, each inset by [`CELL_MARGIN`]; an empty
    /// rectangle at the panel origin for a count without a [`grid`] or an index outside it.
    pub fn cell_above(client: SizeD, count: usize, index: usize, bottom: f64) -> RectD {
        let panel = panel_above(client, bottom);
        let Some((columns, rows)) = grid(count).filter(|_| index < count) else {
            return RectD {
                x: panel.x,
                y: panel.y,
                width: 0.0,
                height: 0.0,
            };
        };
        let column = panel.width / columns as f64;
        let row = panel.height / rows as f64;
        // The first column and row add nothing, so an infinite or NaN size cannot turn their origin into NaN.
        let offset = |place: usize, length: f64| if place == 0 { 0.0 } else { place as f64 * length };
        RectD {
            x: panel.x + offset(index % columns, column) + CELL_MARGIN,
            y: panel.y + offset(index / columns, row) + CELL_MARGIN,
            width: net_max(0.0, column - (2.0 * CELL_MARGIN)),
            height: net_max(0.0, row - (2.0 * CELL_MARGIN)),
        }
    }

    /// C# `Content(client, side)`: `border` inset by the 2 DIP border thickness.
    pub fn content(client: SizeD, side: CompareSide) -> RectD {
        content_above(client, side, PANEL_BOTTOM_MARGIN)
    }

    /// [`content`] for the panel of [`panel_above`].
    pub fn content_above(client: SizeD, side: CompareSide, bottom: f64) -> RectD {
        content_of(border_above(client, side, bottom))
    }

    /// Rust-only (C5): [`cell_above`] inset by the border thickness.
    pub fn cell_content_above(client: SizeD, count: usize, index: usize, bottom: f64) -> RectD {
        content_of(cell_above(client, count, index, bottom))
    }

    /// `border` inset by [`BORDER_THICKNESS`] on every side.
    pub(super) fn content_of(border: RectD) -> RectD {
        RectD {
            x: border.x + BORDER_THICKNESS,
            y: border.y + BORDER_THICKNESS,
            width: net_max(0.0, border.width - (2.0 * BORDER_THICKNESS)),
            height: net_max(0.0, border.height - (2.0 * BORDER_THICKNESS)),
        }
    }

    /// C# `Image(client, side, pixelWidth, pixelHeight)`: `Stretch=Uniform` inside `content`, centred; an empty rectangle at the content origin when the
    /// bitmap or the content is empty (`<= 0`).
    pub fn image(client: SizeD, side: CompareSide, pixel_width: i32, pixel_height: i32) -> RectD {
        image_above(client, side, pixel_width, pixel_height, PANEL_BOTTOM_MARGIN)
    }

    /// [`image`] for the panel of [`panel_above`].
    pub fn image_above(client: SizeD, side: CompareSide, pixel_width: i32, pixel_height: i32, bottom: f64) -> RectD {
        let content = content_above(client, side, bottom);
        if pixel_width <= 0 || pixel_height <= 0 || !(content.width > 0.0 && content.height > 0.0) {
            return RectD {
                x: content.x,
                y: content.y,
                width: 0.0,
                height: 0.0,
            };
        }
        let scale = net_min(
            content.width / f64::from(pixel_width),
            content.height / f64::from(pixel_height),
        );
        let width = f64::from(pixel_width) * scale;
        let height = f64::from(pixel_height) * scale;
        RectD {
            x: content.x + ((content.width - width) / 2.0),
            y: content.y + ((content.height - height) / 2.0),
            width,
            height,
        }
    }

    /// C# `HitTest(client, point)`: the cell whose `border` (borders included, gap and margin excluded) contains the point; Left is tested first.
    pub fn hit_test(client: SizeD, point: PointD) -> Option<CompareSide> {
        hit_test_above(client, point, PANEL_BOTTOM_MARGIN)
    }

    /// [`hit_test`] for the panel of [`panel_above`].
    pub fn hit_test_above(client: SizeD, point: PointD, bottom: f64) -> Option<CompareSide> {
        hit_test_cells_above(client, MIN_CELLS, point, bottom).map(|index| {
            if index == 0 {
                CompareSide::Left
            } else {
                CompareSide::Right
            }
        })
    }

    /// Rust-only (C5): the cell of `count` whose border box (borders included, gaps and margins excluded) contains the point,
    /// lowest index first.
    pub fn hit_test_cells_above(client: SizeD, count: usize, point: PointD, bottom: f64) -> Option<usize> {
        grid(count)?;
        (0..count).find(|&index| {
            let rect = cell_above(client, count, index, bottom);
            rect.width > 0.0 && rect.height > 0.0 && rect.contains(point)
        })
    }
}

/// C# `CompareLayer.Draw(cache, context, client, frame, interpolation)`: fills the panel with the canvas colour, then draws the left and the right
/// cell (border first, then the image under a clip to the cell content). Returns the number of images actually drawn (0..=2). An empty panel draws
/// nothing and returns 0. A disposed or missing buffer still gets its border. `Err` only when the GPU cache or the draw context fails (a disposed
/// buffer or an upload that finds the buffer disposed is `Ok(false)` inside `try_draw`, not an error); `pop_clip` runs even when the draw fails.
pub fn draw(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    client: SizeD,
    frame: &CompareFrame<'_>,
    interpolation: ImageInterpolation,
) -> Result<i32, RenderError> {
    draw_above(
        cache,
        context,
        client,
        frame,
        interpolation,
        layout::PANEL_BOTTOM_MARGIN,
    )
}

/// [`draw`] with `bottom` DIP free below the panel ([`layout::reserve_below`]).
pub fn draw_above(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    client: SizeD,
    frame: &CompareFrame<'_>,
    interpolation: ImageInterpolation,
    bottom: f64,
) -> Result<i32, RenderError> {
    draw_synced(cache, context, client, frame, interpolation, bottom, SyncView::fit())
}

/// [`draw_above`] with the zoom and pan both cells share (Rust-only); [`SyncView::fit`] draws exactly the Fit rectangles.
pub fn draw_synced(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    client: SizeD,
    frame: &CompareFrame<'_>,
    interpolation: ImageInterpolation,
    bottom: f64,
    view: SyncView,
) -> Result<i32, RenderError> {
    draw_cells(
        cache,
        context,
        client,
        &[(frame.left, frame.left_selected), (frame.right, frame.right_selected)],
        interpolation,
        bottom,
        view,
    )
}

/// Rust-only (C5): [`draw_synced`] for the 2 to 4 cells of `frame` (layout [`layout::grid`]); returns the number of images drawn
/// (0..=4). Any other number of cells draws nothing, not even the panel.
pub fn draw_grid(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    client: SizeD,
    frame: &GridFrame<'_>,
    interpolation: ImageInterpolation,
    bottom: f64,
    view: SyncView,
) -> Result<i32, RenderError> {
    let count = frame.images.len();
    if layout::grid(count).is_none() {
        return Ok(0);
    }
    let mut cells: [(Option<&PixelBuffer>, bool); layout::MAX_CELLS] = [(None, false); layout::MAX_CELLS];
    for (index, (cell, &image)) in cells.iter_mut().zip(frame.images).enumerate() {
        *cell = (image, frame.selected == Some(index));
    }
    draw_cells(cache, context, client, &cells[..count], interpolation, bottom, view)
}

/// The panel fill and then every cell in reading order; `cells` holds each cell's image and selection flag.
fn draw_cells(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    client: SizeD,
    cells: &[(Option<&PixelBuffer>, bool)],
    interpolation: ImageInterpolation,
    bottom: f64,
    view: SyncView,
) -> Result<i32, RenderError> {
    let panel = layout::panel_above(client, bottom);
    if !(panel.width > 0.0 && panel.height > 0.0) {
        return Ok(0);
    }
    let theme = theme::active();
    let panel_radius = panel_radius_in(theme, panel);
    if panel_radius > 0.0 {
        context.fill_rounded_rectangle(panel, panel_radius, canvas_in(theme));
    } else {
        context.fill_rectangle(panel, canvas_in(theme));
    }
    let mut drawn = 0;
    for (index, &(pixels, selected)) in cells.iter().enumerate() {
        let border = layout::cell_above(client, cells.len(), index, bottom);
        drawn += draw_cell(cache, context, border, pixels, selected, interpolation, view)?;
    }
    Ok(drawn)
}

fn draw_cell(
    cache: &dyn GpuImageCache,
    context: &mut dyn DrawContext,
    border: RectD,
    pixels: Option<&PixelBuffer>,
    selected: bool,
    interpolation: ImageInterpolation,
    view: SyncView,
) -> Result<i32, RenderError> {
    if !(border.width > 0.0 && border.height > 0.0) {
        return Ok(0);
    }
    let theme = theme::active();
    draw_border(
        context,
        border,
        if selected {
            selected_color_in(theme)
        } else {
            unselected_color_in(theme)
        },
        theme,
    );
    let Some(pixels) = pixels.filter(|pixels| !pixels.is_disposed()) else {
        return Ok(0);
    };
    let content = layout::content_of(border);
    let image = view.image_rect(&SyncCell {
        content,
        bitmap: SizeD {
            width: f64::from(pixels.width()),
            height: f64::from(pixels.height()),
        },
        // Only the zoom limits and 100 % use these, not the drawn rectangle.
        source: SizeD {
            width: 0.0,
            height: 0.0,
        },
        dpi_scale: 1.0,
    });
    context.push_clip(content);
    let drawn = try_draw(cache, context, pixels, image, interpolation, 1.0, 1);
    let popped = context.pop_clip();
    let drawn = drawn?;
    popped?;
    Ok(i32::from(drawn))
}

fn draw_border(context: &mut dyn DrawContext, border: RectD, color: ColorF, theme: Theme) {
    let thickness = layout::BORDER_THICKNESS.min(border.width.min(border.height) / 2.0);
    if let Some((outer, inner_radius)) = border_radii_in(theme, border) {
        // iOS: a rounded ring (outer rounded fill in the border colour, the inner area back in the canvas colour). The image is clipped to the square
        // `layout::content` afterwards, so the corner radius stays below the border inset visually only for small radii; layout and hit tests are unchanged.
        context.fill_rounded_rectangle(border, outer, color);
        let inner = RectD {
            x: border.x + thickness,
            y: border.y + thickness,
            width: (border.width - 2.0 * thickness).max(0.0),
            height: (border.height - 2.0 * thickness).max(0.0),
        };
        if inner.width > 0.0 && inner.height > 0.0 {
            context.fill_rounded_rectangle(inner, inner_radius, canvas_in(theme));
        }
        return;
    }
    context.fill_rectangle(
        RectD {
            x: border.x,
            y: border.y,
            width: border.width,
            height: thickness,
        },
        color,
    );
    context.fill_rectangle(
        RectD {
            x: border.x,
            y: border.bottom() - thickness,
            width: border.width,
            height: thickness,
        },
        color,
    );
    let inner = border.height - (2.0 * thickness);
    if inner > 0.0 {
        context.fill_rectangle(
            RectD {
                x: border.x,
                y: border.y + thickness,
                width: thickness,
                height: inner,
            },
            color,
        );
        context.fill_rectangle(
            RectD {
                x: border.right() - thickness,
                y: border.y + thickness,
                width: thickness,
                height: inner,
            },
            color,
        );
    }
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    fn rect(w: f64, h: f64) -> RectD {
        RectD {
            x: 0.0,
            y: 0.0,
            width: w,
            height: h,
        }
    }

    #[test]
    fn classic_compare_colours_are_the_csharp_literals() {
        assert_eq!(canvas_in(Theme::ClassicDark), color_from_rgb(0x10, 0x10, 0x10, 0xFF));
        assert_eq!(
            selected_color_in(Theme::ClassicDark),
            color_from_rgb(0x32, 0xCD, 0x32, 0xFF)
        );
        assert_eq!(
            unselected_color_in(Theme::ClassicDark),
            color_from_rgb(0x55, 0x55, 0x55, 0xFF)
        );
        // The unit-test binary runs under the process default theme.
        assert_eq!(canvas(), canvas_in(Theme::ClassicDark));
        assert_eq!(selected_color(), selected_color_in(Theme::ClassicDark));
        assert_eq!(unselected_color(), unselected_color_in(Theme::ClassicDark));
    }

    #[test]
    fn ios_compare_colours_come_from_the_ios_tables() {
        for theme in [Theme::IosLight, Theme::IosDark] {
            assert_eq!(canvas_in(theme), palette::get_in(theme, "Dark.CompareCanvas").unwrap());
            assert_eq!(
                selected_color_in(theme),
                palette::get_in(theme, "Dark.CompareSelected").unwrap()
            );
            assert_eq!(
                unselected_color_in(theme),
                palette::get_in(theme, "Dark.CompareUnselected").unwrap()
            );
            assert_ne!(selected_color_in(theme), selected_color_in(Theme::ClassicDark));
            assert_ne!(unselected_color_in(theme), unselected_color_in(Theme::ClassicDark));
            assert_ne!(selected_color_in(theme), unselected_color_in(theme));
        }
    }

    #[test]
    fn classic_border_and_panel_stay_square_and_ios_round() {
        assert_eq!(border_radii_in(Theme::ClassicDark, rect(300.0, 200.0)), None);
        assert_eq!(panel_radius_in(Theme::ClassicDark, rect(300.0, 200.0)), 0.0);
        let corner = theme::metrics::for_theme(Theme::IosLight).corner_radius;
        let (outer, inner) = border_radii_in(Theme::IosLight, rect(300.0, 200.0)).unwrap();
        assert_eq!((outer, inner), (corner, corner - layout::BORDER_THICKNESS));
        assert_eq!(panel_radius_in(Theme::IosDark, rect(300.0, 200.0)), corner);
        // A tiny cell is limited to a capsule and the inner radius never goes negative.
        let (outer, inner) = border_radii_in(Theme::IosDark, rect(6.0, 6.0)).unwrap();
        assert_eq!((outer, inner), (3.0, 1.0));
        let (_, inner) = border_radii_in(Theme::IosDark, rect(2.0, 2.0)).unwrap();
        assert_eq!(inner, 0.0);
    }
}
