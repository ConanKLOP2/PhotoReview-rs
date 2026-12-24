//! Rust-only: workspace layout geometry (ADR-D-2026-12-24).

use pr_app::input::primitives::{RectD, SizeD};
use pr_app::workspace::layout::{Chrome, Side, WorkspaceLayout, WorkspaceModule, WorkspaceView, compute};
use pr_core::settings::workspace_settings::{LayoutChoice, PanelFlags, WorkspaceSettings};

use WorkspaceModule::{Develop, Library};
use WorkspaceView::{Compare, Grid, Loupe, Survey};

fn chrome(module: WorkspaceModule, view: WorkspaceView) -> Chrome {
    Chrome {
        settings: WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
        module,
        view,
        fullscreen: false,
        wanted_side: None,
    }
}

fn library() -> Chrome {
    chrome(Library, Loupe)
}

fn at(width: f64, height: f64, chrome: &Chrome) -> WorkspaceLayout {
    compute(SizeD { width, height }, 1.0, chrome)
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

fn parts(l: &WorkspaceLayout) -> Vec<RectD> {
    let optional = [
        l.top_bar,
        l.left,
        l.right,
        l.tool_bar,
        l.filmstrip,
        l.left_strip,
        l.right_strip,
    ];
    std::iter::once(l.image_area)
        .chain(optional.into_iter().flatten())
        .collect()
}

#[test]
fn classic_returns_the_exact_client() {
    let mut classic = library();
    classic.settings.layout = LayoutChoice::Classic;
    for fullscreen in [false, true] {
        classic.fullscreen = fullscreen;
        for (width, height) in [(1000.3, 700.7), (0.0, 0.0), (f64::NAN, f64::NAN)] {
            let l = compute(SizeD { width, height }, 1.5, &classic);
            assert_eq!(l.image_area, rect(0.0, 0.0, width, height));
            assert_eq!(parts(&l).len(), 1);
        }
    }
}

#[test]
fn smallest_window_has_only_the_top_bar() {
    let l = at(320.0, 240.0, &library());
    assert_eq!(l.image_area, rect(0.0, 36.0, 320.0, 204.0));
    assert_eq!(l.top_bar, Some(rect(0.0, 0.0, 320.0, 36.0)));
    assert_eq!(parts(&l).len(), 2);
}

#[test]
fn one_panel_from_634_both_from_884() {
    let narrow = at(633.0, 720.0, &library());
    assert!(narrow.left.is_none() && narrow.right.is_none());
    assert!(narrow.left_strip.is_none() && narrow.right_strip.is_none());

    for width in [634.0, 883.0] {
        let lib = at(width, 720.0, &library());
        assert!(lib.left.is_some() && lib.right.is_none(), "{width}");
        assert!(lib.left_strip.is_some() && lib.right_strip.is_some());
        let dev = at(width, 720.0, &chrome(Develop, Loupe));
        assert!(dev.left.is_none() && dev.right.is_some(), "{width}");
    }
    assert_eq!(at(634.0, 720.0, &library()).image_area.width, 360.0);

    let both = at(884.0, 720.0, &library());
    assert!(both.left.is_some() && both.right.is_some());
    assert_eq!(both.image_area.width, 360.0);
}

#[test]
fn the_wanted_side_stays_when_only_one_fits() {
    for module in [Library, Develop] {
        for (side, left) in [(Side::Left, true), (Side::Right, false)] {
            let mut c = chrome(module, Loupe);
            c.wanted_side = Some(side);
            let narrow = at(700.0, 720.0, &c);
            assert_eq!(
                (narrow.left.is_some(), narrow.right.is_some()),
                (left, !left),
                "{module:?} {side:?}"
            );
            let wide = at(884.0, 720.0, &c);
            assert!(wide.left.is_some() && wide.right.is_some());
        }
    }
}

#[test]
fn toolbar_and_filmstrip_heights() {
    for (top, tool_from, film_from) in [(true, 272.0, 384.0), (false, 244.0, 356.0)] {
        let mut c = library();
        c.settings.panels.top = top;
        assert!(at(1024.0, tool_from - 1.0, &c).tool_bar.is_none());
        let tool = at(1024.0, tool_from, &c);
        assert!(tool.tool_bar.is_some());
        assert_eq!(tool.image_area.height, 200.0);
        assert!(at(1024.0, film_from - 1.0, &c).filmstrip.is_none());
        let film = at(1024.0, film_from, &c);
        assert!(film.filmstrip.is_some());
        assert_eq!(film.image_area.height, 200.0);
    }
}

#[test]
fn reference_sizes() {
    assert_eq!(at(960.0, 500.0, &library()).image_area, rect(262.0, 36.0, 436.0, 316.0));
    let l = at(1024.0, 720.0, &library());
    assert_eq!(l.image_area, rect(262.0, 36.0, 500.0, 536.0));
    assert_eq!(l.tool_bar, Some(rect(262.0, 572.0, 500.0, 36.0)));
    assert_eq!(l.filmstrip, Some(rect(0.0, 608.0, 1024.0, 112.0)));
    assert_eq!(l.left, Some(rect(12.0, 36.0, 250.0, 572.0)));
    assert_eq!(l.right, Some(rect(762.0, 36.0, 250.0, 572.0)));
}

#[test]
fn closed_panels_keep_their_strips_and_widen_the_centre() {
    let mut c = library();
    c.settings.panels = PanelFlags {
        left: false,
        right: false,
        ..PanelFlags::default()
    };
    let l = at(1024.0, 720.0, &c);
    assert!(l.left.is_none() && l.right.is_none());
    assert!(l.left_strip.is_some() && l.right_strip.is_some());
    assert_eq!(l.image_area.width, 1000.0);

    c.settings.panels.right = true;
    let only_right = at(634.0, 720.0, &c);
    assert!(only_right.left.is_none());
    assert_eq!(only_right.right, Some(rect(372.0, 36.0, 250.0, 572.0)));
    assert_eq!(only_right.image_area.width, 360.0);
}

#[test]
fn fullscreen_hides_everything_in_loupe_compare_survey_only() {
    for view in [Loupe, Compare, Survey] {
        let mut c = chrome(Library, view);
        c.fullscreen = true;
        let l = at(1920.0, 1080.0, &c);
        assert_eq!(l.image_area, rect(0.0, 0.0, 1920.0, 1080.0));
        assert_eq!(parts(&l).len(), 1);
    }
    for (module, view) in [(Library, Grid), (Develop, Loupe)] {
        let mut c = chrome(module, view);
        c.fullscreen = true;
        assert!(at(1920.0, 1080.0, &c).top_bar.is_some(), "{module:?} {view:?}");
    }
}

fn overlap(a: RectD, b: RectD) -> f64 {
    let width = a.right().min(b.right()) - a.x.max(b.x);
    let height = a.bottom().min(b.bottom()) - a.y.max(b.y);
    width.max(0.0) * height.max(0.0)
}

fn check_tiling(width: f64, height: f64, scale: f64, c: &Chrome) {
    let l = compute(SizeD { width, height }, scale, c);
    let all = parts(&l);
    let context = format!("{width}x{height} @{scale} {c:?}");
    let mut total = 0.0;
    for (i, part) in all.iter().enumerate() {
        total += part.width * part.height;
        assert!(part.x >= 0.0 && part.y >= 0.0, "{context}");
        assert!(
            part.right() <= width + 1e-6 && part.bottom() <= height + 1e-6,
            "{context}"
        );
        for edge in [part.x, part.y, part.right(), part.bottom()] {
            let pixels = edge * scale;
            assert!((pixels - pixels.round()).abs() < 1e-6, "{context}: {edge}");
        }
        for other in all.iter().skip(i + 1) {
            assert!(overlap(*part, *other) <= 1e-6, "{context}: {part:?} {other:?}");
        }
    }
    assert!((total - width * height).abs() < 1e-3, "{context}: {total}");
    assert!(l.left.is_none() || l.left_strip.is_some(), "{context}");
    assert!(l.right.is_none() || l.right_strip.is_some(), "{context}");
}

#[test]
fn parts_cover_the_client_and_never_overlap() {
    let sizes = [(320, 240), (960, 500), (1024, 720), (1920, 1080), (3840, 2160)];
    for (px, py) in sizes {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let (width, height) = (f64::from(px) / scale, f64::from(py) / scale);
            if width < 320.0 || height < 240.0 {
                continue;
            }
            for module in [Library, Develop] {
                for view in [Loupe, Grid, Compare, Survey] {
                    for bits in 0..16u8 {
                        let mut c = chrome(module, view);
                        c.settings.panels = PanelFlags {
                            top: bits & 1 != 0,
                            left: bits & 2 != 0,
                            right: bits & 4 != 0,
                            film: bits & 8 != 0,
                        };
                        check_tiling(width, height, scale, &c);
                    }
                }
            }
        }
    }
}

#[test]
fn nan_negative_and_zero_inputs_give_finite_non_negative_rects() {
    let values = [f64::NAN, f64::INFINITY, -5.0, 0.0, 700.0];
    for width in values {
        for height in values {
            for scale in [f64::NAN, 0.0, -1.0, 1.25] {
                for part in parts(&compute(SizeD { width, height }, scale, &library())) {
                    for value in [part.x, part.y, part.width, part.height] {
                        assert!(value.is_finite() && value >= 0.0, "{width} {height} {scale}: {part:?}");
                    }
                }
            }
        }
    }
}
