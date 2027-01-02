//! Rust-only (E6): the layout plan of the export options dialog, measured with the dialog font at three scales. No
//! window is made.

use std::rc::Rc;

use pr_app::localization::export_dialog_texts as texts;
use pr_app::viewmodels::export_dialog::{ExportDialogError, MarkKind};
use pr_core::edit::export_settings::{ExportDialogRequest, ExportOptions};
use pr_platform_win::dialogs::export_options as dialog;
use pr_platform_win::dialogs::file_dialog::NativeShellFileDialog;
use pr_platform_win::dialogs::native::dialog::dpi::{
    ALPHABET, average_char_width, fallback_log_font, scale_dlu_x, scale_dlu_y,
};
use pr_platform_win::dialogs::native::dialog::layout::{button_row_positions, button_row_total, button_width_for};
use pr_platform_win::dialogs::native::dialog::modal::{dialog_ex_style, dialog_style};
use pr_platform_win::dialogs::native::template::{DialogControlClass, DialogItem};
use pr_platform_win::dialogs::task_dialog::NativeTaskDialogPort;
use pr_platform_win::dialogs::zoom_prompt::{DialogMeasure, Placement};
use pr_platform_win::win32::dialog_native::{WS_TABSTOP, gdi32, user32};
use pr_platform_win::win32::structs::{Hdc, Hgdi, Rect};
use pr_platform_win::win32::{api, dialog_native};

const DPIS: [u32; 3] = [96, 144, 192];
const LANGUAGES: [&str; 2] = ["en", "vi"];

/// The units and text sizes of a dialog at one scale, from the screen's device context.
struct Measure {
    dc: Hdc,
    font: Hgdi,
    old: Hgdi,
    average: i32,
    line: i32,
    items: Vec<DialogItem>,
}

impl Measure {
    fn new(dpi: u32, language: &str) -> Self {
        let log_font = dialog_native::user32::non_client_metrics_for_dpi(dpi)
            .ok()
            .map(|metrics| metrics.lfMessageFont)
            .filter(|font| font.lfHeight != 0)
            .unwrap_or_else(|| fallback_log_font(dpi));
        let font = gdi32::create_font_indirect(&log_font);
        assert_ne!(font, 0);
        let dc = user32::get_dc(0);
        assert_ne!(dc, 0);
        let old = gdi32::select_object(dc, font);
        let alphabet = gdi32::get_text_extent_point32(dc, ALPHABET).expect("measure the alphabet");
        Self {
            dc,
            font,
            old,
            average: average_char_width(alphabet.x),
            line: alphabet.y.max(1),
            items: dialog::build_items(language, &"a very long file name ".repeat(20)),
        }
    }

    fn width(&self, text: &str) -> i32 {
        gdi32::get_text_extent_point32(self.dc, text).expect("measure text").x
    }

    fn height(&self, text: &str, width: i32) -> i32 {
        let mut rect = Rect {
            right: width.max(1),
            ..Default::default()
        };
        user32::draw_text(
            self.dc,
            text,
            &mut rect,
            dialog_native::DT_CALCRECT | dialog_native::DT_WORDBREAK | dialog_native::DT_NOPREFIX,
        );
        self.line.max(rect.bottom - rect.top)
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        gdi32::select_object(self.dc, self.old);
        gdi32::delete_object(self.font);
        user32::release_dc(0, self.dc);
    }
}

impl DialogMeasure for Measure {
    fn dx(&self, units: i32) -> i32 {
        scale_dlu_x(units, self.average)
    }
    fn dy(&self, units: i32) -> i32 {
        scale_dlu_y(units, self.line)
    }
    fn line_height(&self) -> i32 {
        self.line
    }
    fn measure_item_height(&self, id: i32, width: i32) -> i32 {
        self.height(&self.item_text(id), width)
    }
    fn measure_text_width(&self, text: &str) -> i32 {
        self.width(text)
    }
    fn measure_text_height(&self, text: &str, width: i32) -> i32 {
        self.height(text, width)
    }
    fn item_text(&self, id: i32) -> String {
        self.items
            .iter()
            .find(|item| item.id == id)
            .map(|item| item.text.clone())
            .unwrap_or_default()
    }
    fn button_width(&self, ids: &[i32]) -> i32 {
        let widths: Vec<i32> = ids.iter().map(|id| self.width(&self.item_text(*id))).collect();
        button_width_for(&widths, self.dx(50), self.dx(16))
    }
    fn button_row_width(&self, ids: &[i32]) -> i32 {
        button_row_total(ids.len(), self.button_width(ids), self.dx(6))
    }
}

/// The plan with the buttons of the bottom row as placements too.
fn everything(measure: &Measure) -> ((i32, i32), Vec<Placement>) {
    let plan = dialog::layout_plan(measure);
    let row = &plan.button_row;
    let width = measure.button_width(&row.ids);
    let xs = button_row_positions(row.client_width, row.right_margin, row.ids.len(), width, measure.dx(6));
    let mut all = plan.placements.clone();
    for (id, x) in row.ids.iter().zip(xs) {
        all.push(Placement::new(*id, x, row.top, width, row.height));
    }
    (plan.client, all)
}

fn overlap(a: &Placement, b: &Placement) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

#[test]
fn every_control_is_inside_the_client_area_and_none_overlaps() {
    for language in LANGUAGES {
        for dpi in DPIS {
            let measure = Measure::new(dpi, language);
            let ((width, height), all) = everything(&measure);
            let mut placed: Vec<i32> = all.iter().map(|p| p.id).collect();
            let mut items: Vec<i32> = measure.items.iter().map(|item| item.id).collect();
            placed.sort_unstable();
            items.sort_unstable();
            assert_eq!(placed, items, "{language} {dpi}");
            for (at, p) in all.iter().enumerate() {
                assert!(
                    p.x >= 0 && p.y >= 0 && p.width > 0 && p.height > 0,
                    "{language} {dpi} {p:?}"
                );
                assert!(
                    p.x + p.width <= width && p.y + p.height <= height,
                    "{language} {dpi} {p:?} in {width} x {height}"
                );
                for other in &all[at + 1..] {
                    assert!(!overlap(p, other), "{language} {dpi} {p:?} {other:?}");
                }
            }
        }
    }
}

#[test]
fn every_text_fits_its_control() {
    let errors = [
        ExportDialogError::Quality,
        ExportDialogError::Side,
        ExportDialogError::TextEmpty,
        ExportDialogError::TextTooLong,
        ExportDialogError::TextUnusable,
        ExportDialogError::Picture,
        ExportDialogError::Size(MarkKind::Text),
        ExportDialogError::Size(MarkKind::Picture),
        ExportDialogError::Opacity,
        ExportDialogError::Margin,
        ExportDialogError::NamePattern,
        ExportDialogError::Folder,
    ];
    for language in LANGUAGES {
        for dpi in DPIS {
            let measure = Measure::new(dpi, language);
            let (_, all) = everything(&measure);
            let placed = |id: i32| all.iter().find(|p| p.id == id).copied().expect("placed");
            let fits = |text: &str, room: i32, id: i32| {
                assert!(
                    measure.width(text) <= room,
                    "{language} {dpi} control {id}: {text:?} needs {} of {room}",
                    measure.width(text)
                );
            };
            for item in &measure.items {
                let p = placed(item.id);
                match item.class {
                    // These wrap.
                    DialogControlClass::Static
                        if [dialog::NOTE_ID, dialog::PATTERN_HINT_ID, dialog::FOLDER_HINT_ID].contains(&item.id) =>
                    {
                        assert!(measure.height(&item.text, p.width) <= p.height, "{language} {dpi}");
                    }
                    // The file name is cut with an ellipsis.
                    DialogControlClass::Static if item.id == dialog::SCOPE_ID => {}
                    DialogControlClass::Static => fits(&item.text, p.width, item.id),
                    DialogControlClass::Button
                        if [dialog::METADATA_ID, dialog::KEEP_LOCATION_ID].contains(&item.id) =>
                    {
                        fits(&item.text, p.width - measure.dx(16), item.id);
                    }
                    DialogControlClass::Button => fits(&item.text, p.width - measure.dx(8), item.id),
                    _ => {}
                }
            }
            for id in dialog::COMBO_IDS {
                for row in dialog::choices(id, language) {
                    fits(&row, placed(id).width - measure.dx(16), id);
                }
            }
            for error in errors {
                fits(
                    &texts::error(language, error),
                    placed(dialog::ERROR_ID).width,
                    dialog::ERROR_ID,
                );
            }
            fits(
                &texts::presets_full(language),
                placed(dialog::ERROR_ID).width,
                dialog::ERROR_ID,
            );
        }
    }
}

#[test]
fn the_window_fits_a_1366_by_768_screen_at_150_percent() {
    for (language, enlarge) in LANGUAGES.into_iter().flat_map(|l| [(l, false), (l, true)]) {
        let mut measure = Measure::new(144, language);
        if enlarge {
            measure.items = dialog::with_enlarge(measure.items.clone(), language);
        }
        let (width, height) = dialog::layout_plan(&measure).client;
        let mut window = Rect {
            right: width,
            bottom: height,
            ..Default::default()
        };
        api::user32::adjust_window_rect_ex_for_dpi(
            &mut window,
            dialog_style(false, true, 0),
            false,
            dialog_ex_style(true),
            144,
        )
        .expect("the frame of the window");
        assert!(window.right - window.left <= 1366, "{language} {window:?}");
        // The taskbar takes 48 units, 72 pixels.
        assert!(window.bottom - window.top <= 768 - 72, "{language} {window:?}");
    }
}

#[test]
fn the_list_that_enlarges_fits_the_window_and_overlaps_nothing() {
    for language in LANGUAGES {
        for dpi in DPIS {
            let mut measure = Measure::new(dpi, language);
            measure.items = dialog::with_enlarge(measure.items.clone(), language);
            let ((width, height), placements) = everything(&measure);
            // The list takes no height: without it the window already nearly fills a 1366 x 768 screen at 150 %.
            assert_eq!(height, dialog::layout_plan(&Measure::new(dpi, language)).client.1);
            let label = placements
                .iter()
                .find(|p| p.id == dialog::UPSCALE_LABEL_ID)
                .expect("the label");
            assert!(
                measure.width(&measure.item_text(dialog::UPSCALE_LABEL_ID)) <= label.width,
                "{language} {dpi}"
            );
            let order: Vec<i32> = measure.items.iter().map(|item| item.id).collect();
            let at = order.iter().position(|id| *id == dialog::UPSCALE_ID).expect("the list");
            assert_eq!(
                (order[at - 1], order[at + 1]),
                (dialog::UPSCALE_LABEL_ID, dialog::EXPORT_ID)
            );
            for (at, p) in placements.iter().enumerate() {
                assert!(p.x >= 0 && p.y >= 0, "{language} {dpi} {p:?}");
                assert!(
                    p.x + p.width <= width && p.y + p.height <= height,
                    "{language} {dpi} {p:?}"
                );
                for other in &placements[at + 1..] {
                    assert!(!overlap(p, other), "{language} {dpi} {p:?} {other:?}");
                }
            }
            let list = placements
                .iter()
                .find(|p| p.id == dialog::UPSCALE_ID)
                .expect("the list");
            for row in dialog::choices(dialog::UPSCALE_ID, language) {
                assert!(
                    measure.width(&row) <= list.width - measure.dx(16),
                    "{language} {dpi} {row}"
                );
            }
        }
    }
}

#[test]
fn the_tab_order_is_the_visual_order_and_labels_precede_their_controls() {
    let items = dialog::build_items("en", "1 photo: a.jpg");
    let stops: Vec<i32> = items
        .iter()
        .filter(|item| item.style & WS_TABSTOP != 0)
        .map(|item| item.id)
        .collect();
    assert_eq!(
        stops,
        [
            dialog::PRESET_ID,
            dialog::NAME_ID,
            dialog::SAVE_PRESET_ID,
            dialog::DELETE_PRESET_ID,
            dialog::FORMAT_ID,
            dialog::QUALITY_ID,
            dialog::SIDE_ID,
            dialog::SIDE_OTHER_ID,
            dialog::MARK_ID,
            dialog::TEXT_ID,
            dialog::COLOUR_ID,
            dialog::SHADOW_ID,
            dialog::PICTURE_ID,
            dialog::BROWSE_ID,
            dialog::ANCHOR_ID,
            dialog::SIZE_ID,
            dialog::OPACITY_ID,
            dialog::MARGIN_ID,
            dialog::PATTERN_ID,
            dialog::FOLDER_ID,
            dialog::FOLDER_BROWSE_ID,
            dialog::SHARPEN_ID,
            dialog::METADATA_ID,
            dialog::KEEP_LOCATION_ID,
            dialog::EXPORT_ID,
            dialog::SAVE_SETTINGS_ID,
            dialog::CANCEL_ID,
        ]
    );
    for (label, control) in [
        (dialog::PRESET_LABEL_ID, dialog::PRESET_ID),
        (dialog::NAME_LABEL_ID, dialog::NAME_ID),
        (dialog::FORMAT_LABEL_ID, dialog::FORMAT_ID),
        (dialog::QUALITY_LABEL_ID, dialog::QUALITY_ID),
        (dialog::SIDE_LABEL_ID, dialog::SIDE_ID),
        (dialog::SIDE_OTHER_LABEL_ID, dialog::SIDE_OTHER_ID),
        (dialog::MARK_LABEL_ID, dialog::MARK_ID),
        (dialog::TEXT_LABEL_ID, dialog::TEXT_ID),
        (dialog::COLOUR_LABEL_ID, dialog::COLOUR_ID),
        (dialog::PICTURE_LABEL_ID, dialog::PICTURE_ID),
        (dialog::ANCHOR_LABEL_ID, dialog::ANCHOR_ID),
        (dialog::SIZE_LABEL_ID, dialog::SIZE_ID),
        (dialog::OPACITY_LABEL_ID, dialog::OPACITY_ID),
        (dialog::MARGIN_LABEL_ID, dialog::MARGIN_ID),
        (dialog::PATTERN_LABEL_ID, dialog::PATTERN_ID),
        (dialog::FOLDER_LABEL_ID, dialog::FOLDER_ID),
        (dialog::SHARPEN_LABEL_ID, dialog::SHARPEN_ID),
    ] {
        let at = items.iter().position(|item| item.id == control).expect("control");
        assert_eq!(items[at - 1].id, label);
    }
}

#[test]
fn the_id_the_dialog_ends_with_picks_the_result() {
    let content = dialog::ExportOptionsContent::new(
        ExportDialogRequest {
            options: ExportOptions::default(),
            mark: None,
            upscale_offered: false,
            presets: Vec::new(),
            language: "en".to_owned(),
            scope: "2 photos".to_owned(),
        },
        Rc::new(NativeShellFileDialog::new()),
        Rc::new(NativeTaskDialogPort::new()),
    );
    assert_eq!(content.result(dialog::EXPORT_ID).map(|r| r.run), Some(true));
    assert_eq!(content.result(dialog::SAVE_SETTINGS_ID).map(|r| r.run), Some(false));
    assert_eq!(content.result(dialog::CANCEL_ID), None);
}
