//! The panel of edit mode (`docs/LIGHTROOM-PLAN.md`, E5): visibility, texts and layout. Rust-only, no C# counterpart.

use crate::overlay_fakes;

use overlay_fakes::FakeTextRenderer;
use pr_app::input::primitives::{PointD, SizeD};
use pr_app::overlay::contracts::{OverlayElement, OverlayLayoutContext};
use pr_app::overlay::edit_panel::{EditPanel, PANEL_ID, ROW_IDS};
use pr_app::overlay::element::ElementNode;
use pr_app::overlay::metadata_badge::MetadataBadge;
use pr_app::overlay::model::{EditPanelModel, OverlayModel};

const ROWS: [&str; 8] = [
    "▸ Exposure +0.50",
    "Temperature 0",
    "Tint 0",
    "Contrast -5",
    "Crop ratio 3:2",
    "Crop size 90.0%",
    "Crop left-right 0",
    "Crop up-down -250",
];

fn model() -> OverlayModel {
    OverlayModel {
        edit_panel: Some(EditPanelModel {
            title: "Quick edit".to_owned(),
            rows: ROWS.map(str::to_owned).to_vec(),
        }),
        metadata_badge_text: "★★★★★  ⚑ Pick  ● Green".to_owned(),
        ..OverlayModel::default()
    }
}

#[test]
fn the_panel_is_hidden_without_values_and_shows_a_title_and_its_rows_with_them() {
    let mut panel = EditPanel::new();
    assert_eq!(panel.base().id(), PANEL_ID);
    assert!(!panel.is_visible());

    panel.apply(&model());

    assert!(panel.is_visible());
    assert_eq!(panel.title().expect("title").text(), "Quick edit");
    let rows: Vec<&str> = (0..ROW_IDS.len())
        .map(|at| panel.row(at).expect("row").text())
        .collect();
    assert_eq!(rows, ROWS);
    assert_eq!(panel.row(7).expect("row").base().id(), ROW_IDS[7]);
    assert!(panel.row(8).is_none());

    panel.apply(&OverlayModel::default());
    assert!(!panel.is_visible());
}

#[test]
fn a_row_the_model_does_not_fill_is_blank() {
    let mut panel = EditPanel::new();
    panel.apply(&model());
    let mut shorter = model();
    if let Some(values) = shorter.edit_panel.as_mut() {
        values.rows.truncate(2);
    }

    panel.apply(&shorter);

    assert_eq!(panel.row(1).expect("row").text(), ROWS[1]);
    assert_eq!(panel.row(2).expect("row").text(), "");
}

#[test]
fn the_panel_sits_at_the_right_edge_under_the_badge_and_takes_no_mouse_input() {
    let renderer = FakeTextRenderer::default();
    let client = SizeD {
        width: 800.0,
        height: 600.0,
    };
    let context = OverlayLayoutContext::new(client, 1.0, &renderer);
    let mut panel = EditPanel::new();
    let mut badge = MetadataBadge::new();
    panel.apply(&model());
    badge.apply(&model());
    panel.arrange(&context);
    badge.arrange(&context);

    let bounds = panel.bounds();
    assert!(bounds.width > 0.0 && bounds.height > 0.0);
    assert!(bounds.x + bounds.width <= client.width - 8.0 + 0.01);
    assert!(bounds.x > client.width / 2.0);
    assert!((bounds.y + bounds.height / 2.0 - client.height / 2.0).abs() < 1.0);
    let badge = badge.bounds();
    assert!(badge.y + badge.height <= bounds.y);
    let middle = PointD {
        x: bounds.x + bounds.width / 2.0,
        y: bounds.y + bounds.height / 2.0,
    };
    assert!(panel.find_at(middle).is_none());
}

#[test]
fn a_model_that_differs_only_in_the_panel_is_not_equal() {
    let mut other = model();
    if let Some(panel) = other.edit_panel.as_mut() {
        panel.rows[0] = "▸ Exposure +0.60".to_owned();
    }

    assert_ne!(model(), other);
    assert_eq!(model(), model());
}
