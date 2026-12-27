//! Rust-only: the layout plan of the form dialog, with a fake measure and with the dialog font at three scales, on a
//! form made to be awkward. No window is made.

use std::rc::Rc;

use pr_core::abstractions::{DialogService, FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_platform_win::dialogs::dialog_service::{LazySecondaryPort, Win32DialogService};
use pr_platform_win::dialogs::file_dialog::NativeShellFileDialog;
use pr_platform_win::dialogs::folder_dialog::{FolderPicker, UnwiredShellFolderDialog};
use pr_platform_win::dialogs::form::{self, FormContent, FormLayoutPlan, PARKED_X, Part};
use pr_platform_win::dialogs::native::dialog::dpi::{
    ALPHABET, average_char_width, fallback_log_font, scale_dlu_x, scale_dlu_y,
};
use pr_platform_win::dialogs::native::dialog::layout::{button_row_positions, button_row_total, button_width_for};
use pr_platform_win::dialogs::native::dialog::{ID_CANCEL, ID_OK};
use pr_platform_win::dialogs::native::template::{DialogControlClass, DialogItem};
use pr_platform_win::dialogs::zoom_prompt::{DialogMeasure, Placement};
use pr_platform_win::win32::dialog_native;
use pr_platform_win::win32::dialog_native::{WS_TABSTOP, gdi32, user32};
use pr_platform_win::win32::structs::{Hdc, Hgdi, Rect};

/// (DPI, average character width, line height) of the fake measure at 100, 150 and 200 %.
const SCALES: [(u32, i32, i32); 3] = [(96, 6, 15), (144, 9, 23), (192, 12, 30)];

const LONG: &str = "Thêm đường viền trắng quanh mỗi ảnh và ghi tên tệp, ngày chụp, máy ảnh, ống kính ở bên dưới";

/// Twenty-five fields of every kind, with headings, long Vietnamese labels, long items and a long note.
fn hostile_fields() -> Vec<FormField> {
    const IDS: [&str; 25] = [
        "f00", "f01", "f02", "f03", "f04", "f05", "f06", "f07", "f08", "f09", "f10", "f11", "f12", "f13", "f14", "f15",
        "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23", "f24",
    ];
    IDS.iter()
        .enumerate()
        .map(|(at, id)| FormField {
            id,
            label: if at % 3 == 0 {
                LONG.to_owned()
            } else {
                format!("Lề trái {at}")
            },
            kind: match at % 7 {
                0 => FormFieldKind::Choice {
                    items: vec!["A4".to_owned(), LONG.to_owned()],
                },
                1 => FormFieldKind::Number {
                    min: 0,
                    max: 100_000,
                    unit: "điểm trên inch".to_owned(),
                },
                2 => FormFieldKind::Check,
                3 => FormFieldKind::Text { max: 200 },
                4 => FormFieldKind::Folder,
                5 => FormFieldKind::File {
                    filter_name: "ICC".to_owned(),
                    pattern: "*.icc;*.icm".to_owned(),
                },
                _ => FormFieldKind::Note,
            },
            tab_group: format!("Nhóm {}", at / 5),
        })
        .collect()
}

/// The units and text sizes of a dialog: fixed numbers, or the screen's device context with the dialog font.
struct Measure {
    average: i32,
    line: i32,
    real: Option<(Hdc, Hgdi, Hgdi)>,
    items: Vec<DialogItem>,
}

impl Measure {
    fn items_of(fields: &[FormField]) -> Vec<DialogItem> {
        let mut items = form::build_items(fields, "vi", "Tạo sách ảnh");
        // The path lines hold the value once the dialog is open.
        for (at, field) in fields.iter().enumerate() {
            if matches!(field.kind, FormFieldKind::Folder | FormFieldKind::File { .. }) {
                let id = form::part_id(at, Part::Control);
                if let Some(item) = items.iter_mut().find(|item| item.id == id) {
                    item.text = format!(r"D:\{}", "Ảnh cưới của hai bạn\\".repeat(20));
                }
            }
        }
        items
    }

    fn fake(fields: &[FormField], average: i32, line: i32) -> Self {
        Self {
            average,
            line,
            real: None,
            items: Self::items_of(fields),
        }
    }

    fn real(fields: &[FormField], dpi: u32) -> Self {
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
            average: average_char_width(alphabet.x),
            line: alphabet.y.max(1),
            real: Some((dc, font, old)),
            items: Self::items_of(fields),
        }
    }

    fn width(&self, text: &str) -> i32 {
        match self.real {
            Some((dc, ..)) => gdi32::get_text_extent_point32(dc, text).map_or(0, |size| size.x),
            None => i32::try_from(text.chars().count()).expect("short text") * self.average,
        }
    }

    fn height(&self, text: &str, width: i32) -> i32 {
        let width = width.max(1);
        match self.real {
            Some((dc, ..)) => {
                let mut rect = Rect {
                    right: width,
                    ..Default::default()
                };
                user32::draw_text(
                    dc,
                    text,
                    &mut rect,
                    dialog_native::DT_CALCRECT | dialog_native::DT_WORDBREAK | dialog_native::DT_NOPREFIX,
                );
                self.line.max(rect.bottom - rect.top)
            }
            None => self.line * ((self.width(text) + width - 1) / width).max(1),
        }
    }
}

impl Drop for Measure {
    fn drop(&mut self) {
        if let Some((dc, font, old)) = self.real {
            gdi32::select_object(dc, old);
            gdi32::delete_object(font);
            user32::release_dc(0, dc);
        }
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

/// The placements that are in the window, the two buttons included.
fn shown(measure: &Measure, plan: &FormLayoutPlan) -> Vec<Placement> {
    let row = &plan.button_row;
    let width = measure.button_width(&row.ids);
    let xs = button_row_positions(row.client_width, row.right_margin, row.ids.len(), width, measure.dx(6));
    plan.placements
        .iter()
        .copied()
        .filter(|p| p.x != PARKED_X)
        .chain(
            row.ids
                .iter()
                .zip(xs)
                .map(|(id, x)| Placement::new(*id, x, row.top, width, row.height)),
        )
        .collect()
}

fn overlap(a: &Placement, b: &Placement) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

fn check(measure: &Measure, fields: &[FormField], max_height: i32, what: &str) {
    let client = form::preferred_size(measure, fields, max_height);
    assert!(client.1 <= max_height, "{what}");
    let first = form::layout_plan(measure, fields, client, 0);
    let (top, viewport) = first.viewport;
    let content_width = client.0
        - 2 * measure.dx(8)
        - if first.scrolls() {
            measure.dx(11) + measure.dx(4)
        } else {
            0
        };

    for row in &first.rows {
        for c in &row.controls {
            assert!(c.x >= 0 && c.y >= 0 && c.width > 0 && c.height > 0, "{what} {c:?}");
            assert!(
                c.x + c.width <= content_width && c.y + c.height <= row.height,
                "{what} {c:?} in {content_width} x {}",
                row.height
            );
        }
    }

    let last = (first.content_height - viewport).max(0);
    let step = usize::try_from(measure.line).expect("positive line");
    for scroll in (0..last).step_by(step).chain([last]) {
        let plan = form::layout_plan(measure, fields, client, scroll);
        assert_eq!(plan.scroll, scroll, "{what}");
        let all = shown(measure, &plan);
        for (at, p) in all.iter().enumerate() {
            assert!(
                p.x >= 0 && p.y >= 0 && p.x + p.width <= client.0 && p.y + p.height <= client.1,
                "{what} {p:?} in {client:?}"
            );
            if form::field_of(p.id).is_some() {
                assert!(p.y >= top && p.y + p.height <= top + viewport, "{what} {p:?}");
            }
            for other in &all[at + 1..] {
                assert!(!overlap(p, other), "{what} {p:?} {other:?}");
            }
        }
    }

    // Every field can be scrolled wholly into view.
    for field in 0..fields.len() {
        let row = first
            .rows
            .iter()
            .rfind(|row| row.field == field)
            .expect("a row per field");
        let plan = form::layout_plan(measure, fields, client, row.top);
        for c in &row.controls {
            let placed = plan.placements.iter().find(|p| p.id == c.id).expect("placed");
            assert_ne!(placed.x, PARKED_X, "{what} field {field} {c:?}");
        }
    }

    // Every control has a place, the scroll bar only when the rows scroll.
    let mut placed: Vec<i32> = first.placements.iter().map(|p| p.id).collect();
    let mut items: Vec<i32> = measure
        .items
        .iter()
        .map(|item| item.id)
        .filter(|id| *id != ID_OK && *id != ID_CANCEL && (first.scrolls() || *id != form::SCROLL_ID))
        .collect();
    placed.sort_unstable();
    items.sort_unstable();
    assert_eq!(placed, items, "{what}");
}

#[test]
fn hostile_form_stays_in_its_rows_and_client_at_three_scales() {
    let fields = hostile_fields();
    for (dpi, average, line) in SCALES {
        for max_height in [700, 100_000] {
            check(
                &Measure::fake(&fields, average, line),
                &fields,
                max_height,
                &format!("fake {dpi} {max_height}"),
            );
            check(
                &Measure::real(&fields, dpi),
                &fields,
                max_height,
                &format!("real {dpi} {max_height}"),
            );
        }
    }
}

#[test]
fn a_form_taller_than_the_screen_gets_a_scroll_bar_and_a_short_one_does_not() {
    let fields = hostile_fields();
    let measure = Measure::fake(&fields, 6, 15);
    let tall = form::preferred_size(&measure, &fields, 700);
    assert_eq!(tall.1, 700);
    let plan = form::layout_plan(&measure, &fields, tall, i32::MAX);
    assert!(plan.scrolls());
    assert_eq!(plan.scroll, plan.content_height - plan.viewport.1);
    assert!(plan.placements.iter().any(|p| p.id == form::SCROLL_ID));

    let few: Vec<FormField> = hostile_fields().into_iter().take(3).collect();
    let measure = Measure::fake(&few, 6, 15);
    let size = form::preferred_size(&measure, &few, 700);
    let plan = form::layout_plan(&measure, &few, size, 50);
    assert!(!plan.scrolls());
    assert_eq!(plan.scroll, 0);
    assert!(
        plan.placements
            .iter()
            .all(|p| p.id != form::SCROLL_ID && p.x != PARKED_X)
    );
}

#[test]
fn the_tab_order_is_the_order_of_the_fields_and_every_id_is_its_own() {
    let fields = hostile_fields();
    let items = form::build_items(&fields, "en", "Print");
    let mut ids: Vec<i32> = items.iter().map(|item| item.id).collect();
    let count = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), count);

    let stops: Vec<i32> = items
        .iter()
        .filter(|item| item.style & WS_TABSTOP != 0)
        .map(|item| item.id)
        .collect();
    let mut expected: Vec<i32> = fields
        .iter()
        .enumerate()
        .filter_map(|(at, field)| match field.kind {
            FormFieldKind::Note => None,
            FormFieldKind::Folder | FormFieldKind::File { .. } => Some(form::part_id(at, Part::Extra)),
            _ => Some(form::part_id(at, Part::Control)),
        })
        .collect();
    expected.extend([ID_OK, ID_CANCEL]);
    assert_eq!(stops, expected);

    for item in &items {
        if let Some((at, part)) = form::field_of(item.id) {
            assert_eq!(form::part_id(at, part), item.id);
            assert!(at < fields.len());
        } else {
            assert!([form::SCROLL_ID, form::ERROR_ID, ID_OK, ID_CANCEL].contains(&item.id));
        }
    }
    assert!(items.iter().any(|item| item.class == DialogControlClass::ScrollBar));
}

struct Small;

impl FormLogic for Small {
    fn fields(&self) -> Vec<FormField> {
        vec![FormField {
            id: "copies",
            label: "Copies".to_owned(),
            kind: FormFieldKind::Number {
                min: 1,
                max: 99,
                unit: String::new(),
            },
            tab_group: String::new(),
        }]
    }

    fn initial(&self) -> FormValues {
        FormValues::default().with("copies", FormValue::Number(500))
    }

    fn state(&self, _: &FormValues) -> FormState {
        FormState::default()
    }

    fn accept_label(&self) -> String {
        "Print".to_owned()
    }
}

#[test]
fn only_ok_answers_with_the_values_and_they_are_in_range() {
    let content = FormContent::new(
        "Print",
        Rc::new(Small),
        Rc::new(NativeShellFileDialog::new()),
        Rc::new(UnwiredShellFolderDialog),
    );
    let values = content.result(ID_OK).expect("accepted");
    assert_eq!(values.number("copies"), Some(99));
    assert_eq!(content.result(ID_CANCEL), None);
}

#[test]
fn a_dialog_service_without_a_window_port_answers_none() {
    let service = Win32DialogService::new(
        Box::new(|| 0),
        FolderPicker::new(Rc::new(UnwiredShellFolderDialog), Box::new(|| 0)),
        Rc::new(LazySecondaryPort::from_value(None)),
    );
    assert_eq!(service.show_form("Print", Rc::new(Small)), None);
}

#[test]
fn reveal_leaves_a_wholly_visible_field_where_it_is_and_else_shows_its_heading_too() {
    let fields = hostile_fields();
    let measure = Measure::fake(&fields, 6, 15);
    let client = form::preferred_size(&measure, &fields, 400);
    let rows = form::layout_plan(&measure, &fields, client, 0).rows;
    let mut of_field = rows.iter().filter(|row| row.field == 5);
    let heading = of_field.next().expect("a heading");
    let row = of_field.next().expect("a field row");
    let margin = measure.dy(4);

    // The heading is above the area, the field wholly inside it: a click must not move the field.
    let plan = form::layout_plan(&measure, &fields, client, row.top);
    assert_eq!(plan.scroll, row.top);
    assert_eq!(plan.reveal_target(5, margin), None);

    // The field itself is cut: the heading comes into view with it.
    let plan = form::layout_plan(&measure, &fields, client, row.top + 1);
    assert_eq!(plan.scroll, row.top + 1);
    assert_eq!(plan.reveal_target(5, margin), Some(heading.top - margin));
}

#[test]
fn a_window_that_grows_under_the_work_area_is_moved_up_but_not_above_it() {
    assert_eq!(form::raised_top((300, 900), (0, 1040)), None);
    assert_eq!(form::raised_top((300, 1040), (0, 1040)), None);
    assert_eq!(form::raised_top((300, 1200), (0, 1040)), Some(140));
    assert_eq!(form::raised_top((300, 1500), (40, 1040)), Some(40));
    assert_eq!(form::raised_top((40, 1500), (40, 1040)), None);
}

struct Ampersand;

impl FormLogic for Ampersand {
    fn fields(&self) -> Vec<FormField> {
        vec![FormField {
            id: "mono",
            label: "Black & white".to_owned(),
            kind: FormFieldKind::Check,
            tab_group: String::new(),
        }]
    }

    fn initial(&self) -> FormValues {
        FormValues::default()
    }

    fn state(&self, _: &FormValues) -> FormState {
        FormState::default()
    }

    fn accept_label(&self) -> String {
        "Print".to_owned()
    }
}

#[test]
fn a_check_box_shows_an_ampersand_of_its_label() {
    let items = form::build_items(&Ampersand.fields(), "en", "Print");
    let check = items
        .iter()
        .find(|item| item.id == form::part_id(0, Part::Control))
        .expect("the check box");
    assert_eq!(check.text, "Black && white");
}
