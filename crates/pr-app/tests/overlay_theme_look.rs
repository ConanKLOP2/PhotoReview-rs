//! Rust-only (no C# test): the draw ops of every overlay element for each theme. ONE test function, in its own test binary,
//! because it changes the process-wide active theme (like `theme_active.rs`).
//!
//! * `ClassicDark`: the ops are exactly the C# ones (rounded fill radius 4 / 6, square toolbar buttons with a 1 DIP border,
//!   no shadow, `Dark.Overlay` of the classic table).
//! * `IosLight` / `IosDark`: a soft shadow, then a rounded translucent panel (capsule or card), buttons without border whose fill
//!   is transparent at rest and an accent tint when hot, pressed or checked; every colour comes from the theme's table.

#[path = "overlay_fakes.rs"]
mod overlay_fakes;

use overlay_fakes::FakeTextRenderer;
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::overlay::capture_badge::CapturePairBadge;
use pr_app::overlay::center_message::CenterMessagePanel;
use pr_app::overlay::contracts::{OverlayElement, OverlayLayoutContext};
use pr_app::overlay::element::{ElementNode, OverlayThickness};
use pr_app::overlay::folder_info::FolderInfoPanel;
use pr_app::overlay::look::{self, TRANSPARENT};
use pr_app::overlay::model::OverlayModel;
use pr_app::overlay::palette;
use pr_app::overlay::status::StatusPanel;
use pr_app::overlay::toolbar::ToolbarPanel;
use pr_app::overlay::zoom_indicator::ZoomIndicatorPanel;
use pr_app::services::render::error::RenderError;
use pr_app::services::render::surface::DrawContext;
use pr_app::services::render::text::TextLayout;
use pr_app::services::render::{ColorF, GpuImage, ImageInterpolation};
use pr_app::theme::{self, Theme};
use pr_imaging::pixels::PixelBuffer;
use pr_l10n::localizer::built_in_english_localizer;

/// The shape ops only (text, clips and opacity are not the subject here).
#[derive(Debug, Clone, PartialEq)]
enum Op {
    Fill(RectD, ColorF),
    Rounded(RectD, f64, ColorF),
    Stroke(RectD, ColorF, f64),
}

impl Op {
    fn colour(&self) -> ColorF {
        match self {
            Op::Fill(_, c) | Op::Rounded(_, _, c) | Op::Stroke(_, c, _) => *c,
        }
    }
}

#[derive(Default)]
struct Ops(Vec<Op>, Vec<ColorF>);

impl DrawContext for Ops {
    fn clear(&mut self, _color: ColorF) {}
    fn draw_image(&mut self, _i: &dyn GpuImage, _d: RectD, _s: Option<RectD>, _q: ImageInterpolation, _o: f32) {}
    fn fill_rectangle(&mut self, rect: RectD, color: ColorF) {
        self.0.push(Op::Fill(rect, color));
    }
    fn fill_rounded_rectangle(&mut self, rect: RectD, radius: f64, color: ColorF) {
        self.0.push(Op::Rounded(rect, radius, color));
    }
    fn draw_rectangle(&mut self, rect: RectD, color: ColorF, stroke_width: f64) {
        self.0.push(Op::Stroke(rect, color, stroke_width));
    }
    fn draw_text(&mut self, _l: &dyn TextLayout, _o: PointD, c: ColorF) -> Result<(), RenderError> {
        self.1.push(c);
        Ok(())
    }
    fn push_clip(&mut self, _r: RectD) {}
    fn pop_clip(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
    fn push_opacity(&mut self, _o: f32) {}
    fn pop_opacity(&mut self) -> Result<(), RenderError> {
        Ok(())
    }
    fn try_read_pixels(&mut self) -> Result<Option<PixelBuffer>, RenderError> {
        Ok(None)
    }
}

fn ops_of(element: &dyn ElementNode) -> Vec<Op> {
    let mut dc = Ops::default();
    element.render(&mut dc);
    dc.0
}

fn model() -> OverlayModel {
    OverlayModel {
        status_panel_visible: true,
        file_info_visible: true,
        status_text: "IMG_0001.JPG".to_owned(),
        exif_visible: true,
        exif_text: "1/250 f/2.8 ISO 100".to_owned(),
        font_size: 14.0,
        exif_font_size: 12.0,
        zoom_indicator_visible: true,
        zoom_indicator_text: "100%".to_owned(),
        folder_info_visible: true,
        folder_info_text: "12 files".to_owned(),
        capture_pair_visible: true,
        capture_pair_text: "A + B".to_owned(),
        center_message_text: "No images".to_owned(),
        ..OverlayModel::default()
    }
}

fn inset(rect: RectD, by: f64) -> RectD {
    RectD {
        x: rect.x + by,
        y: rect.y + by,
        width: rect.width - 2.0 * by,
        height: rect.height - 2.0 * by,
    }
}

/// The expected iOS ops of a panel with `bounds` and `background`: the shadow, then the fill, both with `radius`.
fn ios_panel_ops(theme: Theme, bounds: RectD, radius: f64, background: ColorF) -> Vec<Op> {
    let metrics = theme::metrics::for_theme(theme);
    let shadow = ColorF {
        a: metrics.shadow_alpha * 0.6,
        ..colour(theme, "Dark.Shadow")
    };
    vec![
        Op::Rounded(
            RectD {
                y: bounds.y + metrics.shadow_offset_y,
                ..bounds
            },
            radius,
            shadow,
        ),
        Op::Rounded(bounds, radius, background),
    ]
}

fn colour(theme: Theme, key: &str) -> ColorF {
    palette::get_in(theme, key).expect("key in every table")
}

fn classic_overlay() -> ColorF {
    palette::from_argb(0xB018_1818)
}

#[test]
fn every_overlay_element_draws_the_ops_of_its_theme_and_classic_equals_the_old_ops() {
    let text = FakeTextRenderer::new();
    let ctx = OverlayLayoutContext::new(
        SizeD {
            width: 1000.0,
            height: 700.0,
        },
        1.0,
        &text,
    );
    let texts = built_in_english_localizer();
    let model = model();

    for t in Theme::ALL {
        theme::set_active(t);
        let classic = t == Theme::ClassicDark;
        let overlay = colour(t, "Dark.Overlay");

        let mut toolbar = ToolbarPanel::new(&texts);
        let mut status = StatusPanel::new(&texts);
        let mut zoom = ZoomIndicatorPanel::new(&texts);
        let mut badge = CapturePairBadge::new();
        let mut folder = FolderInfoPanel::new(&texts);
        let mut centre = CenterMessagePanel::new();
        status.apply(&model);
        zoom.apply(&model);
        badge.apply(&model);
        folder.apply(&model);
        centre.apply(&model);
        toolbar.arrange(&ctx);
        status.arrange(&ctx);
        zoom.arrange(&ctx);
        badge.arrange(&ctx);
        folder.arrange(&ctx);
        centre.arrange(&ctx);

        // Toolbar: the panel first, then each button's ops.
        let tb = toolbar.base().bounds();
        let mut expected: Vec<Op> = Vec::new();
        if classic {
            expected.push(Op::Rounded(tb, 4.0, classic_overlay()));
            for button in toolbar.buttons() {
                let b = button.base().bounds();
                expected.push(Op::Fill(b, palette::from_argb(0xFF25_2525)));
                expected.push(Op::Stroke(inset(b, 0.5), palette::from_argb(0xFF45_4545), 1.0));
            }
        } else {
            assert!(tb.height <= look::pill_max_height(t), "the toolbar is a capsule");
            expected.extend(ios_panel_ops(t, tb, tb.height / 2.0, overlay));
            for button in toolbar.buttons() {
                let b = button.base().bounds();
                let r = 10.0_f64.min(b.width.min(b.height) / 2.0);
                expected.push(Op::Rounded(b, r, TRANSPARENT));
            }
        }
        assert_eq!(ops_of(&toolbar), expected, "{t:?} toolbar");

        // Zoom indicator and capture badge: single-line pills (classic: radius 4).
        let singles: [(&str, &dyn ElementNode); 2] = [("zoom", &zoom), ("badge", &badge)];
        for (name, element) in singles {
            let bounds = element.base().bounds();
            let expected = if classic {
                vec![Op::Rounded(bounds, 4.0, classic_overlay())]
            } else {
                assert!(bounds.height <= look::pill_max_height(t));
                ios_panel_ops(t, bounds, bounds.height / 2.0, overlay)
            };
            assert_eq!(ops_of(element), expected, "{t:?} {name}");
        }

        // Folder info: a card (classic 4, iOS 12).
        let fb = folder.base().bounds();
        let expected = if classic {
            vec![Op::Rounded(fb, 4.0, classic_overlay())]
        } else {
            ios_panel_ops(t, fb, 12.0_f64.min(fb.height / 2.0), overlay)
        };
        assert_eq!(ops_of(&folder), expected, "{t:?} folder info");

        // Centre message: a card (classic 6, iOS 12).
        let cb = centre.base().bounds();
        let expected = if classic {
            vec![Op::Rounded(cb, 6.0, classic_overlay())]
        } else {
            ios_panel_ops(t, cb, 12.0, overlay)
        };
        assert_eq!(ops_of(&centre), expected, "{t:?} centre message");

        // Status panel (two text lines): classic radius 4; iOS a capsule when low enough, else the 12 DIP card.
        let sb = status.base().bounds();
        let expected = if classic {
            vec![Op::Rounded(sb, 4.0, classic_overlay())]
        } else {
            let radius = if sb.height > look::pill_max_height(t) {
                12.0
            } else {
                sb.height / 2.0
            };
            ios_panel_ops(t, sb, radius, overlay)
        };
        assert_eq!(ops_of(&status), expected, "{t:?} status");

        // Button states: tints in iOS, the classic palette fills in classic.
        let accent = colour(t, "Dark.Accent");
        let first_fill = |toolbar: &ToolbarPanel| ops_of(toolbar.open_folder()).first().cloned().expect("a fill");
        toolbar.buttons_mut()[0].is_hot = true;
        let hot = first_fill(&toolbar);
        toolbar.buttons_mut()[0].is_pressed = true;
        let pressed = first_fill(&toolbar);
        toolbar.buttons_mut()[0].is_pressed = false;
        toolbar.buttons_mut()[0].is_hot = false;
        toolbar.buttons_mut()[0].is_checked = true;
        let checked = first_fill(&toolbar);
        toolbar.buttons_mut()[0].is_checked = false;
        if classic {
            assert!(matches!(hot, Op::Fill(..)), "square fill in classic");
            assert_eq!(hot.colour(), palette::from_argb(0xFF38_3838));
            assert_eq!(pressed.colour(), palette::from_argb(0xFF44_4444));
            assert_eq!(checked.colour(), palette::from_argb(0xFF44_4444));
        } else {
            assert!(matches!(hot, Op::Rounded(..)), "rounded fill in iOS");
            assert_eq!(
                hot.colour(),
                ColorF {
                    a: look::hover_tint_alpha(t),
                    ..accent
                }
            );
            assert_eq!(
                pressed.colour(),
                ColorF {
                    a: look::pressed_tint_alpha(t),
                    ..accent
                }
            );
            assert_eq!(
                checked.colour(),
                ColorF {
                    a: look::checked_tint_alpha(t),
                    ..accent
                }
            );
        }

        // Icon glyphs: the colour emoji of "Segoe UI" in classic (as C#), the Windows icon font and its code points in iOS so they take the text colour.
        let icon_family = if classic { "Segoe UI" } else { "Segoe MDL2 Assets" };
        let (folder_glyph, gear_glyph) = if classic {
            ("\u{1F4C2}", "\u{2699}")
        } else {
            ("\u{E838}", "\u{E713}")
        };
        assert_eq!(toolbar.open_folder().content(), folder_glyph, "{t:?} folder glyph");
        assert_eq!(toolbar.settings().content(), gear_glyph, "{t:?} gear glyph");
        // The accessible name and tooltip are localised texts, never the glyph.
        for button in [toolbar.open_folder(), toolbar.settings()] {
            assert!(!button.automation_name.is_empty(), "{t:?} automation name");
            assert!(!button.tool_tip.is_empty(), "{t:?} tooltip");
        }
        assert_eq!(look::icon_font_family(t), icon_family);
        assert_eq!(
            toolbar.open_folder().style().font_family,
            icon_family,
            "{t:?} open folder"
        );
        assert_eq!(toolbar.settings().style().font_family, icon_family, "{t:?} settings");
        assert_eq!(toolbar.fit().style().font_family, "Segoe UI", "{t:?} fit");
        assert_eq!(toolbar.open_folder().style().font_size_dip, 16.0);
        let (gear_size, gear_pad_y) = if classic { (12.0, 4.0) } else { (16.0, 2.0) };
        assert_eq!(toolbar.settings().style().font_size_dip, gear_size, "{t:?} gear size");
        assert_eq!(
            toolbar.settings().padding,
            look::scale_padding(t, OverlayThickness::symmetric(8.0, gear_pad_y)),
            "{t:?} gear padding"
        );

        // Disabled button text: `Dark.TextDisabled` in iOS (lighter than the help text), `Dark.TextMuted` in classic.
        toolbar.buttons_mut()[2].is_enabled = false;
        let mut dc = Ops::default();
        toolbar.fit().render(&mut dc);
        let disabled_key = if classic { "Dark.TextMuted" } else { "Dark.TextDisabled" };
        assert_eq!(dc.1, vec![colour(t, disabled_key)], "{t:?} disabled text");
        toolbar.buttons_mut()[2].is_enabled = true;

        // Keyboard focus: two ring strokes, outer accent (iOS) / AccentHover (classic).
        assert!(toolbar.move_focus(true));
        let b = toolbar.open_folder().base().bounds();
        let ring = ops_of(toolbar.open_folder());
        let strokes: Vec<&Op> = ring.iter().filter(|op| matches!(op, Op::Stroke(..))).collect();
        assert_eq!(strokes.len(), 2, "{t:?} focus ring has two lines");
        if classic {
            assert_eq!(
                strokes[0],
                &Op::Stroke(inset(b, 1.0), palette::from_argb(0xFF4A_8BE5), 2.0)
            );
        } else {
            let extra = look::focus_ring_extra_inset(t, 10.0_f64.min(b.width.min(b.height) / 2.0));
            assert_eq!(strokes[0], &Op::Stroke(inset(b, 1.5 + extra), accent, 3.0));
        }
        toolbar.clear_focus();
    }

    theme::set_active(Theme::ClassicDark);
    assert_eq!(theme::active(), Theme::ClassicDark);
}
