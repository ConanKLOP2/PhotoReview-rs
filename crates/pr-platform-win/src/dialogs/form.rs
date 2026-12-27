//! Rust-only, no C# counterpart: the modal option dialog built from a [`FormLogic`]. Every rule is in the logic; this
//! file makes one row of controls per field, places them and copies between them and the values.
//!
//! A form taller than the work area scrolls. The controls stay children of the dialog, so the Tab order is that of the
//! template: a row that is not wholly inside the scrolled area is moved sideways out of the window, never hidden (a
//! hidden control leaves the Tab order), and a control that takes the focus is scrolled into view. The layout is a
//! pure function of a [`DialogMeasure`].

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::Rc;

use pr_app::localization::export_dialog_texts as texts;
use pr_core::abstractions::{
    FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues, complete_values, settle_form,
};
use pr_l10n::localizer::Localizer;

use super::file_dialog::{FileDialogFilter, NativeShellFileDialog, ShellFileDialog};
use super::folder_dialog::{FolderPicker, NativeShellFolderDialog, ShellFolderDialog};
use super::native::chrome::{DialogColors, NativeDialogChrome};
use super::native::controls::basic::ComboBoxControl;
use super::native::controls::custom::ButtonStateControl;
use super::native::dialog::{DialogContent, ID_CANCEL, ID_OK, NativeDialog};
use super::native::template::{DIALOG_STYLE_CHILD, DialogControlClass, DialogItem};
use super::secondary_window_port::PreparedDialog;
use super::settings::dialog::messages::wheel_delta;
use super::settings::dialog::page_layout::{
    bar_line, bar_target, clamp_scroll, ensure_visible_target, scroll_bar_info, wheel_target,
};
use super::zoom_prompt::{ButtonRowPlan, DialogMeasure, Placement, apply_button_row, apply_placements, control_height};
use crate::win32::control_constants::{BS_AUTOCHECKBOX, CBN_SELCHANGE};
use crate::win32::dialog_native::{self as n, user32};
use crate::win32::settings_native as scroll_native;
use crate::win32::structs::{Hwnd, Lparam, Lresult, MonitorInfo, Msg, Rect, ScrollInfo, Wparam};

/// The vertical scroll bar.
pub const SCROLL_ID: i32 = 900;
/// The line under the rows that says why OK is disabled.
pub const ERROR_ID: i32 = 901;
/// The first control id of the fields; each field has four.
const FIRST_FIELD_ID: i32 = 1000;
const IDS_PER_FIELD: i32 = 4;
/// Where the controls of a row outside the scrolled area are put.
pub const PARKED_X: i32 = -32_000;
/// `SS_PATHELLIPSIS`: a long path is cut in its middle; the value is kept apart from the control.
const SS_PATHELLIPSIS: u32 = 0x8000;
const BS_MULTILINE: u32 = 0x2000;
/// A button says when it gets the focus.
const BS_NOTIFY: u32 = 0x4000;
const BN_CLICKED: i32 = 0;
const BN_SETFOCUS: i32 = 6;
const CBN_SETFOCUS: i32 = 3;
const EN_SETFOCUS: i32 = 0x0100;
const EN_KILLFOCUS: i32 = 0x0200;
const WM_MOUSEWHEEL: u32 = 0x020A;
const GW_OWNER: u32 = 4;
const SM_CYSCREEN: i32 = 1;
const MONITOR_DEFAULTTONEAREST: u32 = 2;

/// Which control of a field.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The heading above the first field of a group.
    Heading,
    Label,
    /// The list, box, check box, path line or note.
    Control,
    /// The unit after a number, or the Browse button.
    Extra,
}

/// The control id of `part` of the field at `field`.
pub fn part_id(field: usize, part: Part) -> i32 {
    let field = i32::try_from(field).unwrap_or(i32::MAX);
    let part = match part {
        Part::Heading => 0,
        Part::Label => 1,
        Part::Control => 2,
        Part::Extra => 3,
    };
    FIRST_FIELD_ID.saturating_add(field.saturating_mul(IDS_PER_FIELD).saturating_add(part))
}

/// The field and part of a control id made by [`part_id`].
pub fn field_of(id: i32) -> Option<(usize, Part)> {
    let offset = id.checked_sub(FIRST_FIELD_ID).filter(|offset| *offset >= 0)?;
    let part = match offset % IDS_PER_FIELD {
        0 => Part::Heading,
        1 => Part::Label,
        2 => Part::Control,
        _ => Part::Extra,
    };
    Some((usize::try_from(offset / IDS_PER_FIELD).ok()?, part))
}

/// The heading shown above the field at `at`: its group, where that differs from the group before.
fn heading(fields: &[FormField], at: usize) -> Option<&str> {
    let group = fields.get(at)?.tab_group.as_str();
    let before = at.checked_sub(1).and_then(|before| fields.get(before));
    (!group.is_empty() && before.is_none_or(|field| field.tab_group != group)).then_some(group)
}

/// The controls in Z order, which is the tab order and the visual order: the rows, then the buttons.
pub fn build_items(fields: &[FormField], language: &str, accept: &str) -> Vec<DialogItem> {
    use DialogControlClass as C;
    let label = |id: i32, text: &str, style: u32| {
        DialogItem::new(C::Static, id, text, DIALOG_STYLE_CHILD | n::SS_NOPREFIX | style)
    };
    let edit = |id: i32| {
        DialogItem::new(C::Edit, id, "", DIALOG_STYLE_CHILD | n::WS_TABSTOP | n::ES_AUTOHSCROLL)
            .with_ex_style(n::WS_EX_CLIENTEDGE)
    };
    let button = |id: i32, text: &str, style: u32| {
        DialogItem::new(C::Button, id, text, DIALOG_STYLE_CHILD | n::WS_TABSTOP | style)
    };
    let mut items = Vec::new();
    for (at, field) in fields.iter().enumerate() {
        if let Some(text) = heading(fields, at) {
            items.push(label(part_id(at, Part::Heading), text, 0));
        }
        let control = part_id(at, Part::Control);
        let extra = part_id(at, Part::Extra);
        if !matches!(field.kind, FormFieldKind::Check | FormFieldKind::Note) {
            items.push(label(part_id(at, Part::Label), &field.label, 0));
        }
        match &field.kind {
            FormFieldKind::Choice { .. } => items.push(DialogItem::new(
                C::ComboBox,
                control,
                "",
                DIALOG_STYLE_CHILD | ComboBoxControl::DEFAULT_STYLE,
            )),
            FormFieldKind::Number { unit, .. } => {
                items.push(edit(control));
                if !unit.is_empty() {
                    items.push(label(extra, unit, 0));
                }
            }
            FormFieldKind::Check => items.push(button(
                control,
                // A button reads "&" as the mark of an access key.
                &field.label.replace('&', "&&"),
                BS_AUTOCHECKBOX | BS_MULTILINE | BS_NOTIFY,
            )),
            FormFieldKind::Text { .. } => items.push(edit(control)),
            FormFieldKind::Folder | FormFieldKind::File { .. } => {
                items.push(label(control, "", SS_PATHELLIPSIS));
                items.push(button(extra, &texts::browse(language), n::BS_PUSHBUTTON | BS_NOTIFY));
            }
            FormFieldKind::Note => items.push(label(control, &field.label, 0)),
        }
    }
    items.push(DialogItem::new(
        C::ScrollBar,
        SCROLL_ID,
        "",
        DIALOG_STYLE_CHILD | scroll_native::SBS_VERT,
    ));
    items.push(label(ERROR_ID, "", 0));
    items.push(button(ID_OK, accept, n::BS_DEFPUSHBUTTON));
    items.push(button(ID_CANCEL, &texts::cancel(language), n::BS_PUSHBUTTON));
    items
}

/// The controls of a heading or of a field. `top` is in the scrolled content; the controls are relative to the left of
/// the content and to `top`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormRow {
    /// The index of the field.
    pub field: usize,
    pub top: i32,
    pub height: i32,
    pub controls: Vec<Placement>,
}

/// What [`layout_plan`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormLayoutPlan {
    /// The top and height of the scrolled area, client pixels.
    pub viewport: (i32, i32),
    pub content_height: i32,
    /// The offset asked for, clamped.
    pub scroll: i32,
    pub rows: Vec<FormRow>,
    /// Every control but the two buttons; those of a row outside the scrolled area are at [`PARKED_X`]. The scroll
    /// bar is here only when it is shown.
    pub placements: Vec<Placement>,
    pub button_row: ButtonRowPlan,
}

impl FormLayoutPlan {
    /// The top and bottom of the rows of the field at `field`, in the scrolled content.
    pub fn span(&self, field: usize) -> Option<(i32, i32)> {
        self.rows
            .iter()
            .filter(|row| row.field == field)
            .map(|row| (row.top, row.top + row.height))
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
    }

    /// Where to scroll so that the field at `field`, with its heading, is in view. `None` while the field's own row is
    /// wholly inside: moving it for the heading alone would take it from under a mouse button that is still down.
    pub fn reveal_target(&self, field: usize, margin: i32) -> Option<i32> {
        let row = self.rows.iter().rfind(|row| row.field == field)?;
        if row.top >= self.scroll && row.top + row.height <= self.scroll + self.viewport.1 {
            return None;
        }
        let (top, bottom) = self.span(field)?;
        ensure_visible_target(
            top - self.scroll,
            bottom - self.scroll,
            self.scroll,
            self.viewport.1,
            margin,
        )
    }

    /// Whether the scroll bar is shown.
    pub fn scrolls(&self) -> bool {
        self.content_height > self.viewport.1
    }
}

/// The new top of a window that hangs below the work area: moved up, but not above the work area. `None` when it
/// stays.
pub fn raised_top(window: (i32, i32), work: (i32, i32)) -> Option<i32> {
    let (top, bottom) = window;
    let (work_top, work_bottom) = work;
    let raised = top.saturating_sub(bottom.saturating_sub(work_bottom)).max(work_top);
    (bottom > work_bottom && raised < top).then_some(raised)
}

/// The work area of the monitor of `window`.
fn work_area_of(window: Hwnd) -> Option<Rect> {
    let monitor = crate::win32::api::user32::monitor_from_window(window, MONITOR_DEFAULTTONEAREST);
    let mut info = MonitorInfo::default();
    crate::win32::api::user32::get_monitor_info(monitor, &mut info)
        .ok()
        .map(|()| info.rcWork)
}

/// The rows below the scrolled area: the error line (two lines) and the buttons, with the bottom margin.
fn footer_height(m: &dyn DialogMeasure) -> i32 {
    m.dy(6) + 2 * m.line_height() + m.dy(4) + control_height(m) + m.dy(7)
}

fn scroll_bar_width(m: &dyn DialogMeasure) -> i32 {
    m.dx(11)
}

/// The width of the label column; a longer label wraps.
fn label_width(m: &dyn DialogMeasure, fields: &[FormField]) -> i32 {
    (0..fields.len())
        .map(|at| m.item_text(part_id(at, Part::Label)))
        .filter(|text| !text.is_empty())
        .map(|text| m.measure_text_width(&text) + m.dx(2))
        .max()
        .unwrap_or(0)
        .min(m.dx(160))
}

/// The width the rows want.
fn natural_width(m: &dyn DialogMeasure, fields: &[FormField]) -> i32 {
    let gap = m.dx(4);
    let mut field_width = m.dx(170);
    for (at, field) in fields.iter().enumerate() {
        let extra = part_id(at, Part::Extra);
        let wanted = match &field.kind {
            FormFieldKind::Choice { items } => items
                .iter()
                .map(|item| m.measure_text_width(item) + m.dx(20))
                .max()
                .unwrap_or(0)
                .min(m.dx(230)),
            FormFieldKind::Number { .. } => m.dx(50) + gap + m.measure_text_width(&m.item_text(extra)) + m.dx(2),
            FormFieldKind::Folder | FormFieldKind::File { .. } => m.button_width(&[extra]) + gap + m.dx(90),
            FormFieldKind::Check | FormFieldKind::Text { .. } | FormFieldKind::Note => 0,
        };
        field_width = field_width.max(wanted);
    }
    let labels = label_width(m, fields);
    (labels + gap + field_width)
        .max(m.button_row_width(&[ID_OK, ID_CANCEL]))
        .max(m.dx(250))
}

/// The rows for a content of `width`, and their total height.
fn build_rows(m: &dyn DialogMeasure, fields: &[FormField], width: i32) -> (Vec<FormRow>, i32) {
    let gap = m.dx(4);
    let height = control_height(m);
    let line = m.line_height();
    let text_height = height.min(line + m.dy(2));
    let centred = (height - text_height) / 2;
    let labels = label_width(m, fields);
    let x = if labels > 0 { labels + gap } else { 0 };
    let room = (width - x).max(0);
    let mut rows: Vec<FormRow> = Vec::new();
    let mut y = 0;
    for (at, field) in fields.iter().enumerate() {
        if heading(fields, at).is_some() {
            let id = part_id(at, Part::Heading);
            let top = if rows.is_empty() { y } else { y + m.dy(5) };
            let tall = m.measure_item_height(id, width);
            rows.push(FormRow {
                field: at,
                top,
                height: tall,
                controls: vec![Placement::new(id, 0, 0, width, tall)],
            });
            y = top + tall + m.dy(3);
        }
        let control = part_id(at, Part::Control);
        let extra = part_id(at, Part::Extra);
        let mut controls = Vec::new();
        let mut tall = height;
        if !matches!(field.kind, FormFieldKind::Check | FormFieldKind::Note) {
            let id = part_id(at, Part::Label);
            let wrapped = m.measure_item_height(id, labels);
            controls.push(if wrapped > line {
                Placement::new(id, 0, 0, labels, wrapped)
            } else {
                Placement::new(id, 0, centred, labels, text_height)
            });
            tall = tall.max(wrapped);
        }
        match &field.kind {
            FormFieldKind::Choice { .. } | FormFieldKind::Text { .. } => {
                controls.push(Placement::new(control, x, 0, room, height));
            }
            FormFieldKind::Number { unit, .. } => {
                let number = m.dx(50).min(room);
                controls.push(Placement::new(control, x, 0, number, height));
                if !unit.is_empty() {
                    let wide = (m.measure_text_width(unit) + m.dx(2)).min(room - number - gap);
                    controls.push(Placement::new(extra, x + number + gap, centred, wide, text_height));
                }
            }
            FormFieldKind::Check => {
                let caption = m.measure_text_height(&field.label, (room - m.dx(16)).max(1));
                tall = tall.max(caption + m.dy(4));
                controls.push(Placement::new(control, x, 0, room, tall));
            }
            FormFieldKind::Folder | FormFieldKind::File { .. } => {
                let browse = m.button_width(&[extra]);
                controls.push(Placement::new(control, x, centred, room - browse - gap, text_height));
                controls.push(Placement::new(extra, x + room - browse, 0, browse, height));
            }
            FormFieldKind::Note => {
                tall = m.measure_item_height(control, width);
                controls.push(Placement::new(control, 0, 0, width, tall));
            }
        }
        rows.push(FormRow {
            field: at,
            top: y,
            height: tall,
            controls,
        });
        y += tall + m.dy(3);
    }
    let total = rows.last().map_or(0, |row| row.top + row.height);
    (rows, total)
}

/// The client size: as tall as the rows, but no taller than `max_height`, with room for the scroll bar then.
pub fn preferred_size(m: &dyn DialogMeasure, fields: &[FormField], max_height: i32) -> (i32, i32) {
    let content = natural_width(m, fields);
    let width = content + 2 * m.dx(8);
    let height = m.dy(7) + build_rows(m, fields, content).1 + footer_height(m);
    if height > max_height {
        (width + scroll_bar_width(m) + m.dx(4), max_height)
    } else {
        (width, height)
    }
}

/// Where everything goes in a client area of `client`, scrolled by `scroll`.
pub fn layout_plan(m: &dyn DialogMeasure, fields: &[FormField], client: (i32, i32), scroll: i32) -> FormLayoutPlan {
    let (width, height) = client;
    let margin_x = m.dx(8);
    let margin_y = m.dy(7);
    let gap = m.dx(4);
    let button_height = control_height(m);
    let viewport = (height - margin_y - footer_height(m)).max(0);
    let full = width - 2 * margin_x;
    let mut content = full;
    let (mut rows, mut total) = build_rows(m, fields, content);
    if total > viewport {
        content = full - scroll_bar_width(m) - gap;
        (rows, total) = build_rows(m, fields, content);
    }
    let scroll = clamp_scroll(scroll, total, viewport);
    let mut placements = Vec::new();
    for row in &rows {
        let at = row.top - scroll;
        // A row taller than the area (a very long note) shows as much as fits.
        let shown = at >= 0 && (at + row.height <= viewport || (row.height > viewport && at < viewport));
        for control in &row.controls {
            placements.push(if shown {
                Placement::new(
                    control.id,
                    margin_x + control.x,
                    margin_y + at + control.y,
                    control.width,
                    control.height.min(viewport - at - control.y),
                )
            } else {
                Placement::new(control.id, PARKED_X, margin_y, control.width, control.height)
            });
        }
    }
    if total > viewport {
        placements.push(Placement::new(
            SCROLL_ID,
            margin_x + content + gap,
            margin_y,
            scroll_bar_width(m),
            viewport,
        ));
    }
    let buttons = height - margin_y - button_height;
    let error = 2 * m.line_height();
    placements.push(Placement::new(
        ERROR_ID,
        margin_x,
        buttons - m.dy(4) - error,
        full,
        error,
    ));
    FormLayoutPlan {
        viewport: (margin_y, viewport),
        content_height: total,
        scroll,
        rows,
        placements,
        button_row: ButtonRowPlan {
            client_width: width,
            right_margin: margin_x,
            top: buttons,
            height: button_height,
            ids: vec![ID_OK, ID_CANCEL],
        },
    }
}

/// The `DialogContent` of a form. No `RefCell` borrow is held across an OS call.
pub struct FormContent {
    title: String,
    accept: String,
    language: String,
    logic: Rc<dyn FormLogic>,
    fields: Vec<FormField>,
    values: RefCell<FormValues>,
    state: RefCell<FormState>,
    /// The items each list holds now, by field index.
    listed: RefCell<Vec<Vec<String>>>,
    files: Rc<dyn ShellFileDialog>,
    folders: Rc<dyn ShellFolderDialog>,
    scroll: Cell<i32>,
    /// The window has been laid out, so it is on the monitor it belongs to.
    placed: Cell<bool>,
    /// The controls are being filled: their change notifications say nothing.
    loading: Cell<bool>,
    /// A failed picker, shown until the next change.
    notice: RefCell<Option<String>>,
}

impl fmt::Debug for FormContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormContent")
            .field("title", &self.title)
            .field("values", &self.values)
            .finish_non_exhaustive()
    }
}

impl FormContent {
    pub fn new(
        title: &str,
        logic: Rc<dyn FormLogic>,
        files: Rc<dyn ShellFileDialog>,
        folders: Rc<dyn ShellFolderDialog>,
    ) -> Self {
        let fields = logic.fields();
        let mut values = complete_values(&fields, &logic.initial());
        let state = settle_form(logic.as_ref(), &fields, &mut values);
        Self {
            title: title.to_owned(),
            accept: logic.accept_label(),
            language: Localizer::current().code().to_owned(),
            listed: RefCell::new(vec![Vec::new(); fields.len()]),
            logic,
            fields,
            values: RefCell::new(values),
            state: RefCell::new(state),
            files,
            folders,
            scroll: Cell::new(0),
            placed: Cell::new(false),
            loading: Cell::new(false),
            notice: RefCell::new(None),
        }
    }

    /// What the dialog answers when it ended with `id`.
    pub fn result(&self, id: i32) -> Option<FormValues> {
        (id == ID_OK).then(|| self.values.borrow().clone())
    }

    /// The control of the field at `at` into the values. A path is set by its picker only.
    fn read(&self, dialog: &NativeDialog, at: usize) {
        let Some(field) = self.fields.get(at) else {
            return;
        };
        let id = part_id(at, Part::Control);
        let previous = self.values.borrow().get(field.id).cloned();
        let value = match field.kind {
            FormFieldKind::Choice { .. } => usize::try_from(ComboBoxControl::selected_index(dialog.item(id)))
                .ok()
                .map(FormValue::Choice),
            FormFieldKind::Check => Some(FormValue::Check(ButtonStateControl::is_checked(dialog.item(id)))),
            FormFieldKind::Number { .. } | FormFieldKind::Text { .. } => {
                field.from_box(&dialog.get_item_text(id), previous.as_ref())
            }
            FormFieldKind::Folder | FormFieldKind::File { .. } | FormFieldKind::Note => None,
        };
        if let Some(value) = value {
            self.values.borrow_mut().set(field.id, value);
        }
    }

    /// The value of the field at `at` into its box or path line.
    fn write_text(&self, dialog: &NativeDialog, at: usize) {
        let Some(field) = self.fields.get(at) else {
            return;
        };
        let text = field.shown(self.values.borrow().get(field.id));
        self.loading.set(true);
        dialog.set_item_text(part_id(at, Part::Control), &text);
        self.loading.set(false);
    }

    /// The values into the controls.
    fn load(&self, dialog: &NativeDialog) {
        for (at, field) in self.fields.iter().enumerate() {
            let id = part_id(at, Part::Control);
            match field.kind {
                FormFieldKind::Check => {
                    let on = self.values.borrow().check(field.id).unwrap_or(false);
                    ButtonStateControl::set_checked(dialog.item(id), on);
                }
                FormFieldKind::Text { max } => {
                    // SAFETY: EM_SETLIMITTEXT takes an integer and no pointer; the handle is a control of this dialog.
                    unsafe { user32::send_message(dialog.item(id), n::EM_SETLIMITTEXT, max.max(1), 0) };
                    self.write_text(dialog, at);
                }
                FormFieldKind::Number { .. } | FormFieldKind::Folder | FormFieldKind::File { .. } => {
                    self.write_text(dialog, at);
                }
                FormFieldKind::Choice { .. } | FormFieldKind::Note => {}
            }
        }
    }

    /// Asks the logic about the values and shows the answer. `true` when a note changed, so the rows may need another
    /// height.
    fn refresh(&self, dialog: &NativeDialog) -> bool {
        let state = settle_form(self.logic.as_ref(), &self.fields, &mut self.values.borrow_mut());
        let mut moved = false;
        self.loading.set(true);
        for (at, field) in self.fields.iter().enumerate() {
            let control = dialog.item(part_id(at, Part::Control));
            match field.kind {
                FormFieldKind::Choice { .. } => {
                    let items = state.items_of(field);
                    let stale = self
                        .listed
                        .borrow()
                        .get(at)
                        .is_some_and(|listed| listed.as_slice() != items);
                    if stale {
                        ComboBoxControl::clear(control);
                        for item in items {
                            ComboBoxControl::add(control, item);
                        }
                        if let Some(listed) = self.listed.borrow_mut().get_mut(at) {
                            *listed = items.to_vec();
                        }
                    }
                    let chosen = self.values.borrow().choice(field.id);
                    let chosen = chosen.and_then(|index| i32::try_from(index).ok()).unwrap_or(-1);
                    ComboBoxControl::select(control, chosen);
                }
                FormFieldKind::Note => {
                    let note = state.note_of(field);
                    if NativeDialog::get_text(control) != note {
                        dialog.set_item_text(part_id(at, Part::Control), note);
                        moved = true;
                    }
                }
                _ => {}
            }
            let enabled = state.is_enabled(field.id);
            for part in [Part::Control, Part::Extra] {
                // The unit after a number stays readable.
                let unit = part == Part::Extra && matches!(field.kind, FormFieldKind::Number { .. });
                let child = dialog.item(part_id(at, part));
                if child != 0 && !unit {
                    user32::enable_window(child, enabled);
                }
            }
        }
        let message = self.notice.borrow().clone().or_else(|| state.error.clone());
        dialog.set_item_text(ERROR_ID, message.as_deref().unwrap_or(""));
        user32::enable_window(dialog.item(ID_OK), state.error.is_none());
        *self.state.borrow_mut() = state;
        self.loading.set(false);
        moved
    }

    /// Shows the new state after a change of a value.
    fn changed(&self, dialog: &NativeDialog) {
        self.notice.borrow_mut().take();
        if self.refresh(dialog) {
            let (width, height) = self.preferred_client_size(dialog);
            // Read before the resize: a window that then hangs over the edge may count as on the next monitor.
            let work = work_area_of(dialog.hwnd());
            dialog.resize_client(width, height);
            if let Some(work) = work {
                keep_above(dialog.hwnd(), work);
            }
            dialog.run_layout();
        }
    }

    fn plan(&self, dialog: &NativeDialog, scroll: i32) -> FormLayoutPlan {
        layout_plan(dialog, &self.fields, dialog.current_client_size(), scroll)
    }

    fn set_scroll(&self, dialog: &NativeDialog, scroll: i32) {
        let plan = self.plan(dialog, scroll);
        if plan.scroll != self.scroll.get() {
            self.scroll.set(plan.scroll);
            dialog.run_layout();
        }
    }

    /// Scrolls the field that took the focus into view.
    fn reveal(&self, dialog: &NativeDialog, at: usize) {
        let plan = self.plan(dialog, self.scroll.get());
        if let Some(target) = plan.reveal_target(at, dialog.dy(4)) {
            self.set_scroll(dialog, target);
        }
    }

    fn scroll_by_wheel(&self, dialog: &NativeDialog, wparam: Wparam) {
        self.set_scroll(
            dialog,
            wheel_target(self.scroll.get(), wheel_delta(wparam), dialog.line_height()),
        );
    }

    fn scroll_by_bar(&self, dialog: &NativeDialog, code: i32) {
        let mut info = ScrollInfo {
            fMask: windows::Win32::UI::WindowsAndMessaging::SCROLLINFO_MASK(
                scroll_native::SIF_POS | scroll_native::SIF_TRACKPOS,
            ),
            ..Default::default()
        };
        scroll_native::get_scroll_info(dialog.item(SCROLL_ID), scroll_native::SB_CTL, &mut info);
        let viewport = self.plan(dialog, self.scroll.get()).viewport.1;
        let target = bar_target(
            code,
            self.scroll.get(),
            bar_line(dialog.line_height()),
            viewport,
            info.nTrackPos,
        );
        self.set_scroll(dialog, target);
    }

    fn browse(&self, dialog: &NativeDialog, at: usize) {
        let Some(field) = self.fields.get(at) else {
            return;
        };
        let picked = match &field.kind {
            FormFieldKind::Folder => {
                let current = self.values.borrow().text(field.id).map(str::to_owned);
                let initial = FolderPicker::usable_initial_folder(current.as_deref());
                self.folders.show(dialog.hwnd(), &field.label, initial.as_deref())
            }
            FormFieldKind::File { filter_name, pattern } => {
                let filter = FileDialogFilter {
                    name: filter_name.clone(),
                    pattern: pattern.clone(),
                };
                self.files.pick_open_file(dialog.hwnd(), &field.label, &[filter], None)
            }
            _ => return,
        };
        match picked {
            Ok(Some(path)) => {
                self.values.borrow_mut().set(field.id, FormValue::Text(path));
                self.write_text(dialog, at);
                self.changed(dialog);
            }
            Ok(None) => {}
            Err(_) => {
                *self.notice.borrow_mut() = Some(texts::file_dialog_failed(&self.language));
                self.refresh(dialog);
            }
        }
    }

    /// The tallest client area that fits the work area of the monitor the dialog is, or will be, on.
    fn max_client_height(&self, dialog: &NativeDialog) -> i32 {
        let owner = user32::get_window(dialog.hwnd(), GW_OWNER);
        let on = if self.placed.get() || owner == 0 {
            dialog.hwnd()
        } else {
            owner
        };
        let work = work_area_of(on).map_or_else(
            || crate::win32::api::user32::get_system_metrics(SM_CYSCREEN),
            |work| work.bottom.saturating_sub(work.top),
        );
        work.saturating_sub(dialog.window_size_for_client(0, 0).1)
    }
}

impl DialogContent for FormContent {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn items(&self) -> Vec<DialogItem> {
        build_items(&self.fields, &self.language, &self.accept)
    }

    fn header_control_ids(&self) -> Vec<i32> {
        (0..self.fields.len())
            .filter(|at| heading(&self.fields, *at).is_some())
            .map(|at| part_id(at, Part::Heading))
            .collect()
    }

    fn preferred_client_size(&self, dialog: &NativeDialog) -> (i32, i32) {
        preferred_size(dialog, &self.fields, self.max_client_height(dialog))
    }

    fn layout_controls(&self, dialog: &NativeDialog, client_width: i32, client_height: i32) {
        let mut plan = layout_plan(dialog, &self.fields, (client_width, client_height), self.scroll.get());
        self.scroll.set(plan.scroll);
        // The height of a drop-down list window is that of its open list.
        for placement in &mut plan.placements {
            let choice = field_of(placement.id).is_some_and(|(at, part)| {
                part == Part::Control
                    && matches!(
                        self.fields.get(at).map(|field| &field.kind),
                        Some(FormFieldKind::Choice { .. })
                    )
            });
            if choice {
                placement.height += dialog.dy(100);
            }
        }
        apply_placements(dialog, &plan.placements);
        apply_button_row(dialog, &plan.button_row);
        dialog.show_item(SCROLL_ID, plan.scrolls());
        if let Some(bar) = scroll_bar_info(plan.content_height, plan.viewport.1, plan.scroll) {
            let info = ScrollInfo {
                fMask: windows::Win32::UI::WindowsAndMessaging::SCROLLINFO_MASK(
                    scroll_native::SIF_RANGE | scroll_native::SIF_PAGE | scroll_native::SIF_POS,
                ),
                nMin: bar.min,
                nMax: bar.max,
                nPage: bar.page,
                nPos: bar.pos,
                ..Default::default()
            };
            scroll_native::set_scroll_info(dialog.item(SCROLL_ID), scroll_native::SB_CTL, &info, true);
        }
    }

    fn on_initialized(&self, dialog: &NativeDialog) {
        // Laid out first, so that no text is set into a box of no size (which leaves it scrolled to its end).
        let (width, height) = self.preferred_client_size(dialog);
        self.layout_controls(dialog, width, height);
        self.load(dialog);
        self.refresh(dialog);
        self.placed.set(true);
    }

    fn static_text_color(&self, _dialog: &NativeDialog, id: i32) -> u32 {
        if id == ERROR_ID {
            return DialogColors::warning();
        }
        let note = field_of(id).is_some_and(|(at, part)| {
            part == Part::Control && matches!(self.fields.get(at).map(|field| &field.kind), Some(FormFieldKind::Note))
        });
        if note {
            DialogColors::text_secondary()
        } else {
            DialogColors::text()
        }
    }

    fn on_command(&self, dialog: &NativeDialog, id: i32, notification: i32) -> bool {
        if self.loading.get() {
            return false;
        }
        let Some((at, part)) = field_of(id) else {
            return false;
        };
        let Some(field) = self.fields.get(at) else {
            return false;
        };
        match (&field.kind, part, notification) {
            (FormFieldKind::Choice { .. }, Part::Control, CBN_SELCHANGE)
            | (FormFieldKind::Check, Part::Control, BN_CLICKED)
            | (FormFieldKind::Number { .. } | FormFieldKind::Text { .. }, Part::Control, n::EN_CHANGE) => {
                self.read(dialog, at);
                self.changed(dialog);
            }
            (FormFieldKind::Number { .. }, Part::Control, EN_KILLFOCUS) => self.write_text(dialog, at),
            (FormFieldKind::Folder | FormFieldKind::File { .. }, Part::Extra, BN_CLICKED) => self.browse(dialog, at),
            (FormFieldKind::Choice { .. }, Part::Control, CBN_SETFOCUS)
            | (FormFieldKind::Check, Part::Control, BN_SETFOCUS)
            | (FormFieldKind::Number { .. } | FormFieldKind::Text { .. }, Part::Control, EN_SETFOCUS)
            | (FormFieldKind::Folder | FormFieldKind::File { .. }, Part::Extra, BN_SETFOCUS) => {
                self.reveal(dialog, at);
            }
            _ => return false,
        }
        true
    }

    fn on_scroll(&self, dialog: &NativeDialog, id: i32, code: i32) {
        if id == SCROLL_ID {
            self.scroll_by_bar(dialog, code);
        }
    }

    fn on_window_message(
        &self,
        dialog: &NativeDialog,
        message: u32,
        wparam: Wparam,
        _lparam: Lparam,
    ) -> Option<Lresult> {
        if message != WM_MOUSEWHEEL {
            return None;
        }
        self.scroll_by_wheel(dialog, wparam);
        Some(0)
    }

    /// A closed list takes the wheel for itself and changes its value; the form scrolls instead.
    fn on_dialog_key(&self, dialog: &NativeDialog, message: &Msg) -> bool {
        if message.message != WM_MOUSEWHEEL {
            return false;
        }
        let target = message.hwnd.0 as isize;
        let on_list = target != 0
            && self.fields.iter().enumerate().any(|(at, field)| {
                matches!(field.kind, FormFieldKind::Choice { .. }) && dialog.item(part_id(at, Part::Control)) == target
            });
        if !on_list || ComboBoxControl::is_dropped(target) {
            return false;
        }
        self.scroll_by_wheel(dialog, message.wParam.0);
        true
    }

    fn on_ok(&self, dialog: &NativeDialog) -> bool {
        // Enter does not leave a number box: clamp it now, and stay open when that changes what the user sees.
        let mut clamped = false;
        for (at, field) in self.fields.iter().enumerate() {
            self.read(dialog, at);
            if !matches!(field.kind, FormFieldKind::Number { .. }) {
                continue;
            }
            let shown = dialog.get_item_text(part_id(at, Part::Control));
            if shown.trim().parse::<i64>().ok() != self.values.borrow().number(field.id) {
                self.write_text(dialog, at);
                clamped = true;
            }
        }
        self.refresh(dialog);
        !clamped && self.state.borrow().error.is_none()
    }
}

/// Moves `window` up when its bottom is under the `work` area, where the buttons could not be reached.
fn keep_above(window: Hwnd, work: Rect) {
    let Ok(frame) = crate::win32::api::user32::get_window_rect(window) else {
        return;
    };
    if let Some(top) = raised_top((frame.top, frame.bottom), (work.top, work.bottom)) {
        // SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
        let _ = crate::win32::api::user32::set_window_pos(window, 0, frame.left, top, 0, 0, 0x0001 | 0x0004 | 0x0010);
    }
}

/// A form dialog: the native handle plus its content.
pub struct FormDialog {
    native: NativeDialog,
    content: Rc<FormContent>,
}

impl fmt::Debug for FormDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FormDialog")
            .field("native", &self.native)
            .finish_non_exhaustive()
    }
}

impl FormDialog {
    /// `files` and `folders` are the pickers of the Browse buttons.
    pub fn new(
        title: &str,
        logic: Rc<dyn FormLogic>,
        chrome: Option<Rc<dyn NativeDialogChrome>>,
        files: Rc<dyn ShellFileDialog>,
        folders: Rc<dyn ShellFolderDialog>,
    ) -> Self {
        let content = Rc::new(FormContent::new(title, logic, files, folders));
        let native = NativeDialog::with_chrome(content.clone(), chrome);
        Self { native, content }
    }

    pub fn native(&self) -> &NativeDialog {
        &self.native
    }

    pub fn content(&self) -> &Rc<FormContent> {
        &self.content
    }

    /// The port's way in, with the system's pickers.
    pub fn prepare(
        title: &str,
        logic: Rc<dyn FormLogic>,
        chrome: Option<Rc<dyn NativeDialogChrome>>,
    ) -> PreparedDialog<Option<FormValues>> {
        let dialog = Self::new(
            title,
            logic,
            chrome,
            Rc::new(NativeShellFileDialog::new()),
            Rc::new(NativeShellFolderDialog::new()),
        );
        let content = Rc::clone(&dialog.content);
        PreparedDialog::new(dialog.native, Box::new(move |id| content.result(id)))
    }
}
