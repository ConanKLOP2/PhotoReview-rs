//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the modal export options dialog. Every rule is in
//! [`ExportDialogModel`]; this file builds the controls, places them and copies between them and the model.
//!
//! Three columns (the file left, the watermark in the middle, the name and folder right) keep it lower than a 1366 x 768 screen at 150 %. The layout is a
//! pure function of a [`DialogMeasure`], as in `rename_prompt`. The preset and the longest side each are a drop-down
//! list beside a box, because the dialog chrome paints no editable combo box.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::path::Path;
use std::rc::Rc;

use pr_app::localization::{export_dialog_texts as texts, export_texts};
use pr_app::viewmodels::export_dialog::{
    ExportControl, ExportDialogButton, ExportDialogModel, MarkKind, PresetStep, SIDE_CHOICES,
};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{ExportDialogRequest, ExportDialogResult, Sharpening, Upscale, WatermarkAnchor};

use super::file_dialog::{FileDialogFilter, NativeShellFileDialog, ShellFileDialog};
use super::folder_dialog::{NativeShellFolderDialog, ShellFolderDialog, UnwiredShellFolderDialog};
use super::native::chrome::{DialogColors, NativeDialogChrome};
use super::native::controls::basic::ComboBoxControl;
use super::native::controls::custom::ButtonStateControl;
use super::native::dialog::{DialogContent, ID_CANCEL, ID_OK, NativeDialog};
use super::native::template::{DIALOG_STYLE_CHILD, DialogControlClass, DialogItem};
use super::secondary_window_port::PreparedDialog;
use super::task_dialog::{NativeTaskDialogPort, TaskDialogKind, TaskDialogPort};
use super::zoom_prompt::{ButtonRowPlan, DialogMeasure, Placement, apply_button_row, apply_placements, control_height};
use crate::win32::control_constants::{BS_AUTOCHECKBOX, CBN_SELCHANGE};
use crate::win32::dialog_native::{self as n, user32};
use crate::win32::messages::IDYES;

pub const SCOPE_ID: i32 = 100;
pub const PRESET_LABEL_ID: i32 = 110;
pub const PRESET_ID: i32 = 111;
pub const NAME_LABEL_ID: i32 = 112;
pub const NAME_ID: i32 = 113;
pub const SAVE_PRESET_ID: i32 = 114;
pub const DELETE_PRESET_ID: i32 = 115;
pub const FORMAT_LABEL_ID: i32 = 116;
pub const FORMAT_ID: i32 = 117;
pub const QUALITY_LABEL_ID: i32 = 118;
pub const QUALITY_ID: i32 = 119;
pub const SIDE_LABEL_ID: i32 = 120;
pub const SIDE_ID: i32 = 121;
pub const SIDE_OTHER_LABEL_ID: i32 = 122;
pub const SIDE_OTHER_ID: i32 = 123;
pub const NOTE_ID: i32 = 124;
pub const UPSCALE_LABEL_ID: i32 = 125;
pub const UPSCALE_ID: i32 = 126;
pub const MARK_LABEL_ID: i32 = 130;
pub const MARK_ID: i32 = 131;
pub const TEXT_LABEL_ID: i32 = 132;
pub const TEXT_ID: i32 = 133;
pub const COLOUR_LABEL_ID: i32 = 134;
pub const COLOUR_ID: i32 = 135;
pub const SHADOW_ID: i32 = 136;
pub const PICTURE_LABEL_ID: i32 = 137;
pub const PICTURE_ID: i32 = 138;
pub const BROWSE_ID: i32 = 139;
pub const ANCHOR_LABEL_ID: i32 = 140;
pub const ANCHOR_ID: i32 = 141;
pub const SIZE_LABEL_ID: i32 = 142;
pub const SIZE_ID: i32 = 143;
pub const OPACITY_LABEL_ID: i32 = 144;
pub const OPACITY_ID: i32 = 145;
pub const MARGIN_LABEL_ID: i32 = 146;
pub const MARGIN_ID: i32 = 147;
pub const PATTERN_LABEL_ID: i32 = 160;
pub const PATTERN_ID: i32 = 161;
pub const PATTERN_HINT_ID: i32 = 162;
pub const FOLDER_LABEL_ID: i32 = 163;
pub const FOLDER_ID: i32 = 164;
pub const FOLDER_BROWSE_ID: i32 = 165;
pub const FOLDER_HINT_ID: i32 = 166;
pub const SHARPEN_LABEL_ID: i32 = 167;
pub const SHARPEN_ID: i32 = 168;
pub const METADATA_ID: i32 = 169;
pub const KEEP_LOCATION_ID: i32 = 170;
pub const ERROR_ID: i32 = 150;
/// The default button.
pub const EXPORT_ID: i32 = ID_OK;
pub const SAVE_SETTINGS_ID: i32 = 151;
pub const CANCEL_ID: i32 = ID_CANCEL;

/// The drop-down lists; their placements are those of the closed box.
pub const COMBO_IDS: [i32; 7] = [PRESET_ID, FORMAT_ID, SIDE_ID, MARK_ID, COLOUR_ID, ANCHOR_ID, SHARPEN_ID];

/// `SS_ENDELLIPSIS`: a long file name is cut with an ellipsis.
const SS_ENDELLIPSIS: u32 = 0x4000;

/// The rows of each list but the presets, in their order.
pub fn choices(id: i32, language: &str) -> Vec<String> {
    match id {
        FORMAT_ID => ExportFormat::ALL
            .iter()
            .map(|format| export_texts::format_name(*format).to_owned())
            .collect(),
        SIDE_ID => std::iter::once(texts::side_original(language))
            .chain(SIDE_CHOICES.iter().map(ToString::to_string))
            .chain(std::iter::once(texts::side_other(language)))
            .collect(),
        MARK_ID => MarkKind::ALL
            .iter()
            .map(|kind| texts::mark_kind(language, *kind))
            .collect(),
        COLOUR_ID => vec![texts::white(language), texts::black(language)],
        SHARPEN_ID => Sharpening::ALL
            .iter()
            .map(|choice| texts::sharpening(language, *choice))
            .collect(),
        ANCHOR_ID => WatermarkAnchor::ALL
            .iter()
            .map(|anchor| texts::anchor(language, *anchor))
            .collect(),
        UPSCALE_ID => std::iter::once(texts::enlarge_off(language))
            .chain(
                Upscale::ALL
                    .iter()
                    .map(|upscale| texts::enlarge_row(language, upscale.factor())),
            )
            .collect(),
        _ => Vec::new(),
    }
}

/// The controls in Z order, which is the tab order and the visual order: the left column, the right one, the buttons.
/// A label precedes its control.
pub fn build_items(language: &str, scope: &str) -> Vec<DialogItem> {
    use DialogControlClass as C;
    let label = |id: i32, text: String| DialogItem::new(C::Static, id, text, DIALOG_STYLE_CHILD | n::SS_NOPREFIX);
    let edit = |id: i32| {
        DialogItem::new(C::Edit, id, "", DIALOG_STYLE_CHILD | n::WS_TABSTOP | n::ES_AUTOHSCROLL)
            .with_ex_style(n::WS_EX_CLIENTEDGE)
    };
    let list = |id: i32| DialogItem::new(C::ComboBox, id, "", DIALOG_STYLE_CHILD | ComboBoxControl::DEFAULT_STYLE);
    let button = |id: i32, text: String, style: u32| {
        DialogItem::new(C::Button, id, text, DIALOG_STYLE_CHILD | n::WS_TABSTOP | style)
    };
    let l = language;
    vec![
        DialogItem::new(
            C::Static,
            SCOPE_ID,
            scope,
            DIALOG_STYLE_CHILD | n::SS_NOPREFIX | SS_ENDELLIPSIS,
        ),
        label(PRESET_LABEL_ID, texts::preset(l)),
        list(PRESET_ID),
        label(NAME_LABEL_ID, texts::preset_name(l)),
        edit(NAME_ID),
        button(SAVE_PRESET_ID, texts::save_preset(l), n::BS_PUSHBUTTON),
        button(DELETE_PRESET_ID, texts::delete_preset(l), n::BS_PUSHBUTTON),
        label(FORMAT_LABEL_ID, texts::format(l)),
        list(FORMAT_ID),
        label(QUALITY_LABEL_ID, texts::quality(l)),
        edit(QUALITY_ID),
        label(SIDE_LABEL_ID, texts::longest_side(l)),
        list(SIDE_ID),
        label(SIDE_OTHER_LABEL_ID, texts::pixels(l)),
        edit(SIDE_OTHER_ID),
        label(NOTE_ID, export_texts::sixteen_note(l)),
        label(MARK_LABEL_ID, texts::watermark(l)),
        list(MARK_ID),
        label(TEXT_LABEL_ID, texts::text(l)),
        edit(TEXT_ID),
        label(COLOUR_LABEL_ID, texts::colour(l)),
        list(COLOUR_ID),
        button(SHADOW_ID, texts::shadow(l), BS_AUTOCHECKBOX),
        label(PICTURE_LABEL_ID, texts::picture_file(l)),
        edit(PICTURE_ID),
        button(BROWSE_ID, texts::browse(l), n::BS_PUSHBUTTON),
        label(ANCHOR_LABEL_ID, texts::position(l)),
        list(ANCHOR_ID),
        label(SIZE_LABEL_ID, texts::size(l)),
        edit(SIZE_ID),
        label(OPACITY_LABEL_ID, texts::opacity(l)),
        edit(OPACITY_ID),
        label(MARGIN_LABEL_ID, texts::margin(l)),
        edit(MARGIN_ID),
        label(PATTERN_LABEL_ID, texts::file_name(l)),
        edit(PATTERN_ID),
        label(PATTERN_HINT_ID, texts::name_hint(l)),
        label(FOLDER_LABEL_ID, texts::target_folder(l)),
        edit(FOLDER_ID),
        button(FOLDER_BROWSE_ID, texts::browse(l), n::BS_PUSHBUTTON),
        label(FOLDER_HINT_ID, texts::folder_hint(l)),
        label(SHARPEN_LABEL_ID, texts::sharpening_label(l)),
        list(SHARPEN_ID),
        button(METADATA_ID, texts::keywords_rating(l), BS_AUTOCHECKBOX),
        button(KEEP_LOCATION_ID, texts::keep_location(l), BS_AUTOCHECKBOX),
        label(ERROR_ID, String::new()),
        button(EXPORT_ID, texts::run(l), n::BS_DEFPUSHBUTTON),
        button(SAVE_SETTINGS_ID, texts::save_settings(l), n::BS_PUSHBUTTON),
        button(CANCEL_ID, texts::cancel(l), n::BS_PUSHBUTTON),
    ]
}

/// `items` with the list that enlarges, at the left of the bottom row: neither column has room for one more row on a
/// 1366 x 768 screen at 150 %.
pub fn with_enlarge(mut items: Vec<DialogItem>, language: &str) -> Vec<DialogItem> {
    let added = [
        DialogItem::new(
            DialogControlClass::Static,
            UPSCALE_LABEL_ID,
            texts::enlarge(language),
            DIALOG_STYLE_CHILD | n::SS_NOPREFIX,
        ),
        DialogItem::new(
            DialogControlClass::ComboBox,
            UPSCALE_ID,
            "",
            DIALOG_STYLE_CHILD | ComboBoxControl::DEFAULT_STYLE,
        ),
    ];
    let after = items
        .iter()
        .position(|item| item.id == ERROR_ID)
        .map_or(items.len(), |at| at + 1);
    for (offset, item) in added.into_iter().enumerate() {
        items.insert(after + offset, item);
    }
    items
}

/// What [`layout_plan`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportLayoutPlan {
    /// The client width and height.
    pub client: (i32, i32),
    /// Every control but the three buttons of the bottom row.
    pub placements: Vec<Placement>,
    pub button_row: ButtonRowPlan,
}

/// One column as it grows downwards.
struct Column<'a> {
    m: &'a dyn DialogMeasure,
    x: i32,
    field_x: i32,
    label_width: i32,
    field_width: i32,
    y: i32,
}

impl Column<'_> {
    /// A label and, beside it, `fields` as `(id, x offset, width)`.
    fn row(&mut self, placements: &mut Vec<Placement>, label: i32, fields: &[(i32, i32, i32)]) {
        let height = control_height(self.m);
        let text_height = height.min(self.m.line_height() + self.m.dy(2));
        placements.push(Placement::new(
            label,
            self.x,
            self.y + (height - text_height) / 2,
            self.label_width,
            text_height,
        ));
        self.fields(placements, fields);
    }

    fn fields(&mut self, placements: &mut Vec<Placement>, fields: &[(i32, i32, i32)]) {
        let height = control_height(self.m);
        for (id, offset, width) in fields {
            placements.push(Placement::new(*id, self.field_x + offset, self.y, *width, height));
        }
        self.y += height + self.m.dy(3);
    }
}

/// Where everything goes. The client size follows the texts of the controls.
pub fn layout_plan(m: &dyn DialogMeasure) -> ExportLayoutPlan {
    let margin_x = m.dx(8);
    let margin_y = m.dy(7);
    let gap = m.dx(4);
    let column_gap = m.dx(12);
    let row_height = control_height(m);
    let label_width = |ids: &[i32]| {
        ids.iter()
            .map(|id| m.measure_text_width(&m.item_text(*id)))
            .max()
            .unwrap_or(0)
            + m.dx(2)
    };
    // Empty without the list that enlarges.
    let enlarges = !m.item_text(UPSCALE_LABEL_ID).is_empty();
    let left_label = label_width(&[
        PRESET_LABEL_ID,
        NAME_LABEL_ID,
        FORMAT_LABEL_ID,
        QUALITY_LABEL_ID,
        SIDE_LABEL_ID,
        SIDE_OTHER_LABEL_ID,
    ]);
    let right_label = label_width(&[
        MARK_LABEL_ID,
        TEXT_LABEL_ID,
        COLOUR_LABEL_ID,
        PICTURE_LABEL_ID,
        ANCHOR_LABEL_ID,
        SIZE_LABEL_ID,
        OPACITY_LABEL_ID,
        MARGIN_LABEL_ID,
    ]);
    let preset_button = m.button_width(&[SAVE_PRESET_ID, DELETE_PRESET_ID]);
    let browse = m.button_width(&[BROWSE_ID]);
    let colour = m.dx(56);
    let shadow = m.measure_text_width(&m.item_text(SHADOW_ID)) + m.dx(16);
    let left_field = m.dx(100).max(2 * preset_button + gap);
    let right_field = m.dx(130).max(browse + gap + m.dx(60)).max(colour + gap + shadow);
    let left_width = left_label + gap + left_field;
    let right_width = right_label + gap + right_field;
    let buttons = [EXPORT_ID, SAVE_SETTINGS_ID, CANCEL_ID];
    let enlarge_label = label_width(&[UPSCALE_LABEL_ID]);
    let enlarge_field = m.dx(80);
    let bottom_width = m.button_row_width(&buttons)
        + if enlarges {
            enlarge_label + gap + enlarge_field + column_gap
        } else {
            0
        };
    // The name of the file and its folder, and below them the sharpening and what is kept of the photo's metadata.
    let target_width = m.dx(120);
    let columns = left_width + column_gap + right_width + column_gap + target_width;
    let width = columns.max(bottom_width) + 2 * margin_x;
    let content = width - 2 * margin_x;

    let mut placements = vec![Placement::new(SCOPE_ID, margin_x, margin_y, content, m.line_height())];
    let top = margin_y + m.line_height() + m.dy(5);

    let mut left = Column {
        m,
        x: margin_x,
        field_x: margin_x + left_label + gap,
        label_width: left_label,
        field_width: left_field,
        y: top,
    };
    let whole = left.field_width;
    left.row(&mut placements, PRESET_LABEL_ID, &[(PRESET_ID, 0, whole)]);
    left.row(&mut placements, NAME_LABEL_ID, &[(NAME_ID, 0, whole)]);
    left.fields(
        &mut placements,
        &[
            (SAVE_PRESET_ID, 0, preset_button),
            (DELETE_PRESET_ID, preset_button + gap, preset_button),
        ],
    );
    left.row(&mut placements, FORMAT_LABEL_ID, &[(FORMAT_ID, 0, whole)]);
    left.row(&mut placements, QUALITY_LABEL_ID, &[(QUALITY_ID, 0, whole)]);
    left.row(&mut placements, SIDE_LABEL_ID, &[(SIDE_ID, 0, whole)]);
    left.row(&mut placements, SIDE_OTHER_LABEL_ID, &[(SIDE_OTHER_ID, 0, whole)]);
    let note_height = m.measure_item_height(NOTE_ID, left_width);
    placements.push(Placement::new(NOTE_ID, margin_x, left.y, left_width, note_height));
    left.y += note_height + m.dy(3);

    let right_x = margin_x + left_width + column_gap;
    let target_x = right_x + right_width + column_gap;
    let mut right = Column {
        m,
        x: right_x,
        field_x: right_x + right_label + gap,
        label_width: right_label,
        field_width: right_field,
        y: top,
    };
    let whole = right.field_width;
    right.row(&mut placements, MARK_LABEL_ID, &[(MARK_ID, 0, whole)]);
    right.row(&mut placements, TEXT_LABEL_ID, &[(TEXT_ID, 0, whole)]);
    right.row(
        &mut placements,
        COLOUR_LABEL_ID,
        &[(COLOUR_ID, 0, colour), (SHADOW_ID, colour + gap, shadow)],
    );
    let path = whole - browse - gap;
    right.row(
        &mut placements,
        PICTURE_LABEL_ID,
        &[(PICTURE_ID, 0, path), (BROWSE_ID, path + gap, browse)],
    );
    right.row(&mut placements, ANCHOR_LABEL_ID, &[(ANCHOR_ID, 0, whole)]);
    right.row(&mut placements, SIZE_LABEL_ID, &[(SIZE_ID, 0, whole)]);
    right.row(&mut placements, OPACITY_LABEL_ID, &[(OPACITY_ID, 0, whole)]);
    right.row(&mut placements, MARGIN_LABEL_ID, &[(MARGIN_ID, 0, whole)]);

    // A third column: the window has width to spare but no height for two more rows.
    let mut y = top;
    let browse_folder = m.button_width(&[FOLDER_BROWSE_ID]);
    for (label, field, hint) in [
        (PATTERN_LABEL_ID, PATTERN_ID, PATTERN_HINT_ID),
        (FOLDER_LABEL_ID, FOLDER_ID, FOLDER_HINT_ID),
    ] {
        placements.push(Placement::new(label, target_x, y, target_width, m.line_height()));
        y += m.line_height() + m.dy(1);
        if field == FOLDER_ID {
            let path = target_width - browse_folder - gap;
            placements.push(Placement::new(field, target_x, y, path, row_height));
            placements.push(Placement::new(
                FOLDER_BROWSE_ID,
                target_x + path + gap,
                y,
                browse_folder,
                row_height,
            ));
        } else {
            placements.push(Placement::new(field, target_x, y, target_width, row_height));
        }
        y += row_height + m.dy(1);
        let height = m.measure_item_height(hint, target_width);
        placements.push(Placement::new(hint, target_x, y, target_width, height));
        y += height + m.dy(4);
    }
    placements.push(Placement::new(
        SHARPEN_LABEL_ID,
        target_x,
        y,
        target_width,
        m.line_height(),
    ));
    y += m.line_height() + m.dy(1);
    placements.push(Placement::new(SHARPEN_ID, target_x, y, target_width, row_height));
    y += row_height + m.dy(3);
    placements.push(Placement::new(METADATA_ID, target_x, y, target_width, row_height));
    y += row_height + m.dy(3);
    placements.push(Placement::new(KEEP_LOCATION_ID, target_x, y, target_width, row_height));
    y += row_height + m.dy(3);

    let mut y = left.y.max(right.y).max(y);
    placements.push(Placement::new(ERROR_ID, margin_x, y, content, m.line_height()));
    y += m.line_height() + m.dy(6);
    if enlarges {
        let mut bottom = Column {
            m,
            x: margin_x,
            field_x: margin_x + enlarge_label + gap,
            label_width: enlarge_label,
            field_width: enlarge_field,
            y,
        };
        bottom.row(&mut placements, UPSCALE_LABEL_ID, &[(UPSCALE_ID, 0, enlarge_field)]);
    }
    ExportLayoutPlan {
        client: (width, y + row_height + margin_y),
        placements,
        button_row: ButtonRowPlan {
            client_width: width,
            right_margin: margin_x,
            top: y,
            height: row_height,
            ids: buttons.to_vec(),
        },
    }
}

/// The `DialogContent` of the export options dialog. No `RefCell` borrow is held across an OS call.
pub struct ExportOptionsContent {
    model: RefCell<ExportDialogModel>,
    language: String,
    scope: String,
    /// The list that enlarges is shown.
    enlarge: bool,
    files: Rc<dyn ShellFileDialog>,
    folders: Rc<dyn ShellFolderDialog>,
    questions: Rc<dyn TaskDialogPort>,
    /// The controls are being filled: their change notifications say nothing.
    loading: Cell<bool>,
    /// A refusal to show until the next change.
    notice: RefCell<Option<String>>,
}

impl fmt::Debug for ExportOptionsContent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportOptionsContent")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// The index chosen in the list `id`; 0 when none is.
fn chosen(dialog: &NativeDialog, id: i32) -> usize {
    usize::try_from(ComboBoxControl::selected_index(dialog.item(id))).unwrap_or(0)
}

fn select(dialog: &NativeDialog, id: i32, index: Option<usize>) {
    let index = index.and_then(|index| i32::try_from(index).ok()).unwrap_or(-1);
    ComboBoxControl::select(dialog.item(id), index);
}

impl ExportOptionsContent {
    pub fn new(
        request: ExportDialogRequest,
        files: Rc<dyn ShellFileDialog>,
        questions: Rc<dyn TaskDialogPort>,
    ) -> Self {
        Self {
            model: RefCell::new(ExportDialogModel::new(&request)),
            language: request.language,
            scope: request.scope,
            enlarge: request.upscale_offered,
            files,
            folders: Rc::new(UnwiredShellFolderDialog),
            questions,
            loading: Cell::new(false),
            notice: RefCell::new(None),
        }
    }

    /// The dialog that picks the target folder; without one the button does nothing.
    #[must_use]
    pub fn with_folders(mut self, folders: Rc<dyn ShellFolderDialog>) -> Self {
        self.folders = folders;
        self
    }

    /// What the dialog answers when it ended with `id`.
    pub fn result(&self, id: i32) -> Option<ExportDialogResult> {
        let button = match id {
            EXPORT_ID => ExportDialogButton::Export,
            SAVE_SETTINGS_ID => ExportDialogButton::SaveSettings,
            _ => ExportDialogButton::Cancel,
        };
        self.model.borrow().result(button)
    }

    /// The controls into the model. The kind of watermark is left to [`Self::change_mark`]: the size box belongs to
    /// the kind the model has.
    fn read(&self, dialog: &NativeDialog) {
        let format = ExportFormat::ALL.get(chosen(dialog, FORMAT_ID)).copied();
        let anchor = WatermarkAnchor::ALL.get(chosen(dialog, ANCHOR_ID)).copied();
        let side = chosen(dialog, SIDE_ID);
        let white = chosen(dialog, COLOUR_ID) == 0;
        // The first row is "Off"; without the list the value stays.
        let upscale = self.enlarge.then(|| {
            chosen(dialog, UPSCALE_ID)
                .checked_sub(1)
                .and_then(|at| Upscale::ALL.get(at).copied())
        });
        let shadow = ButtonStateControl::is_checked(dialog.item(SHADOW_ID));
        let sharpening = Sharpening::ALL.get(chosen(dialog, SHARPEN_ID)).copied();
        let keywords_rating = ButtonStateControl::is_checked(dialog.item(METADATA_ID));
        let keep_location = ButtonStateControl::is_checked(dialog.item(KEEP_LOCATION_ID));
        let [name_pattern, folder] = [PATTERN_ID, FOLDER_ID].map(|id| dialog.get_item_text(id));
        let [name, quality, side_other, text, picture, size, opacity, margin] = [
            NAME_ID,
            QUALITY_ID,
            SIDE_OTHER_ID,
            TEXT_ID,
            PICTURE_ID,
            SIZE_ID,
            OPACITY_ID,
            MARGIN_ID,
        ]
        .map(|id| dialog.get_item_text(id));
        let mut model = self.model.borrow_mut();
        let form = &mut model.form;
        form.format = format.unwrap_or(form.format);
        form.anchor = anchor.unwrap_or(form.anchor);
        form.side = side;
        form.upscale = upscale.unwrap_or(form.upscale);
        form.white = white;
        form.shadow = shadow;
        form.sharpening = sharpening.unwrap_or(form.sharpening);
        form.keywords_rating = keywords_rating;
        form.keep_location = keep_location;
        form.name = name;
        form.quality = quality;
        form.side_other = side_other;
        form.text = text;
        form.picture = picture;
        form.set_size(size);
        form.opacity = opacity;
        form.margin = margin;
        form.name_pattern = name_pattern;
        form.folder = folder;
    }

    /// The model into the controls.
    fn load(&self, dialog: &NativeDialog) {
        let form = self.model.borrow().form.clone();
        self.loading.set(true);
        select(
            dialog,
            FORMAT_ID,
            ExportFormat::ALL.iter().position(|f| *f == form.format),
        );
        select(dialog, SIDE_ID, Some(form.side));
        if self.enlarge {
            let row = Upscale::ALL.iter().position(|u| Some(*u) == form.upscale);
            select(dialog, UPSCALE_ID, Some(row.map_or(0, |at| at + 1)));
        }
        select(dialog, MARK_ID, MarkKind::ALL.iter().position(|k| *k == form.mark));
        select(dialog, COLOUR_ID, Some(usize::from(!form.white)));
        select(
            dialog,
            ANCHOR_ID,
            WatermarkAnchor::ALL.iter().position(|a| *a == form.anchor),
        );
        ButtonStateControl::set_checked(dialog.item(SHADOW_ID), form.shadow);
        select(
            dialog,
            SHARPEN_ID,
            Sharpening::ALL.iter().position(|s| *s == form.sharpening),
        );
        ButtonStateControl::set_checked(dialog.item(METADATA_ID), form.keywords_rating);
        ButtonStateControl::set_checked(dialog.item(KEEP_LOCATION_ID), form.keep_location);
        dialog.set_item_text(NAME_ID, &form.name);
        dialog.set_item_text(QUALITY_ID, &form.quality);
        dialog.set_item_text(SIDE_OTHER_ID, &form.side_other);
        dialog.set_item_text(TEXT_ID, &form.text);
        dialog.set_item_text(PICTURE_ID, &form.picture);
        dialog.set_item_text(SIZE_ID, form.size());
        dialog.set_item_text(OPACITY_ID, &form.opacity);
        dialog.set_item_text(MARGIN_ID, &form.margin);
        dialog.set_item_text(PATTERN_ID, &form.name_pattern);
        dialog.set_item_text(FOLDER_ID, &form.folder);
        self.loading.set(false);
        self.refresh(dialog);
    }

    /// The enabled states, the 16-bit note, the error line and the preset the name names.
    fn refresh(&self, dialog: &NativeDialog) {
        let (states, sixteen, message, preset) = {
            let model = self.model.borrow();
            let message = self
                .notice
                .borrow()
                .clone()
                .or_else(|| model.error().map(|error| texts::error(&self.language, error)));
            (
                ExportControl::ALL.map(|control| (control_id(control), model.enabled(control))),
                model.shows_sixteen_note(),
                message.unwrap_or_default(),
                model.named_preset(),
            )
        };
        for (id, enabled) in states {
            let control = dialog.item(id);
            if control != 0 {
                user32::enable_window(control, enabled);
            }
        }
        dialog.show_item(NOTE_ID, sixteen);
        dialog.set_item_text(ERROR_ID, &message);
        select(dialog, PRESET_ID, preset);
    }

    fn fill_presets(&self, dialog: &NativeDialog) {
        let names: Vec<String> = self.model.borrow().presets().iter().map(|p| p.name.clone()).collect();
        let list = dialog.item(PRESET_ID);
        ComboBoxControl::clear(list);
        for name in names {
            ComboBoxControl::add(list, &name);
        }
    }

    fn change_mark(&self, dialog: &NativeDialog) {
        self.read(dialog);
        let kind = MarkKind::ALL.get(chosen(dialog, MARK_ID));
        let size = {
            let mut model = self.model.borrow_mut();
            if let Some(kind) = kind {
                model.form.mark = *kind;
            }
            model.form.size().to_owned()
        };
        self.loading.set(true);
        dialog.set_item_text(SIZE_ID, &size);
        self.loading.set(false);
        self.refresh(dialog);
    }

    fn ask(&self, dialog: &NativeDialog, question: &str) -> bool {
        let title = texts::title(&self.language);
        self.questions
            .show(dialog.hwnd(), &title, question, TaskDialogKind::Confirmation)
            == IDYES
    }

    fn save_preset(&self, dialog: &NativeDialog) {
        self.read(dialog);
        let mut step = self.model.borrow_mut().save_preset(false);
        if let PresetStep::AskReplace(name) = &step {
            if !self.ask(dialog, &texts::replace_question(&self.language, name)) {
                return;
            }
            step = self.model.borrow_mut().save_preset(true);
        }
        if step == PresetStep::Full {
            *self.notice.borrow_mut() = Some(texts::presets_full(&self.language));
        }
        self.fill_presets(dialog);
        self.refresh(dialog);
    }

    fn delete_preset(&self, dialog: &NativeDialog) {
        self.read(dialog);
        let Some(name) = self.model.borrow().delete_target().map(str::to_owned) else {
            return;
        };
        if !self.ask(dialog, &texts::delete_question(&self.language, &name)) {
            return;
        }
        self.model.borrow_mut().delete_preset();
        self.fill_presets(dialog);
        self.load(dialog);
        // The button that had the focus is disabled now.
        user32::set_focus(dialog.item(NAME_ID));
    }

    fn browse_folder(&self, dialog: &NativeDialog) {
        let title = texts::choose_folder(&self.language);
        let current = dialog.get_item_text(FOLDER_ID);
        // A folder that is gone cannot be the one the picker starts in.
        let start = Some(current.trim()).filter(|folder| Path::new(folder).is_dir());
        match self.folders.show(dialog.hwnd(), &title, start) {
            Ok(Some(path)) => {
                dialog.set_item_text(FOLDER_ID, &path);
                self.read(dialog);
                self.refresh(dialog);
            }
            Ok(None) => {}
            Err(_) => {
                *self.notice.borrow_mut() = Some(texts::file_dialog_failed(&self.language));
                self.refresh(dialog);
            }
        }
    }

    fn browse(&self, dialog: &NativeDialog) {
        let filters = [FileDialogFilter {
            name: texts::picture_filter(&self.language),
            pattern: "*.png;*.jpg;*.jpeg;*.tif;*.tiff;*.bmp".to_owned(),
        }];
        let title = texts::picture_file(&self.language);
        match self.files.pick_open_file(dialog.hwnd(), &title, &filters, None) {
            Ok(Some(path)) => {
                dialog.set_item_text(PICTURE_ID, &path);
                self.read(dialog);
                self.refresh(dialog);
            }
            Ok(None) => {}
            Err(_) => {
                *self.notice.borrow_mut() = Some(texts::file_dialog_failed(&self.language));
                self.refresh(dialog);
            }
        }
    }
}

/// The window a [`ExportControl`] stands for.
pub fn control_id(control: ExportControl) -> i32 {
    match control {
        ExportControl::Quality => QUALITY_ID,
        ExportControl::Side => SIDE_ID,
        ExportControl::SideOther => SIDE_OTHER_ID,
        ExportControl::Upscale => UPSCALE_ID,
        ExportControl::Mark => MARK_ID,
        ExportControl::Text => TEXT_ID,
        ExportControl::Colour => COLOUR_ID,
        ExportControl::Shadow => SHADOW_ID,
        ExportControl::Picture => PICTURE_ID,
        ExportControl::Browse => BROWSE_ID,
        ExportControl::Anchor => ANCHOR_ID,
        ExportControl::Size => SIZE_ID,
        ExportControl::Opacity => OPACITY_ID,
        ExportControl::Margin => MARGIN_ID,
        ExportControl::Sharpening => SHARPEN_ID,
        ExportControl::SavePreset => SAVE_PRESET_ID,
        ExportControl::DeletePreset => DELETE_PRESET_ID,
        ExportControl::Export => EXPORT_ID,
        ExportControl::SaveSettings => SAVE_SETTINGS_ID,
    }
}

impl DialogContent for ExportOptionsContent {
    fn title(&self) -> String {
        texts::title(&self.language)
    }

    fn items(&self) -> Vec<DialogItem> {
        let items = build_items(&self.language, &self.scope);
        if self.enlarge {
            with_enlarge(items, &self.language)
        } else {
            items
        }
    }

    fn preferred_client_size(&self, dialog: &NativeDialog) -> (i32, i32) {
        layout_plan(dialog).client
    }

    fn layout_controls(&self, dialog: &NativeDialog, _client_width: i32, _client_height: i32) {
        let mut plan = layout_plan(dialog);
        // The height of a drop-down list window is that of its open list.
        for placement in &mut plan.placements {
            if COMBO_IDS.contains(&placement.id) || placement.id == UPSCALE_ID {
                placement.height += dialog.dy(100);
            }
        }
        apply_placements(dialog, &plan.placements);
        apply_button_row(dialog, &plan.button_row);
    }

    fn on_initialized(&self, dialog: &NativeDialog) {
        self.fill_presets(dialog);
        for id in COMBO_IDS.into_iter().chain(self.enlarge.then_some(UPSCALE_ID)) {
            for row in choices(id, &self.language) {
                ComboBoxControl::add(dialog.item(id), &row);
            }
        }
        self.load(dialog);
    }

    fn static_text_color(&self, _dialog: &NativeDialog, id: i32) -> u32 {
        match id {
            ERROR_ID => DialogColors::warning(),
            NOTE_ID => DialogColors::text_secondary(),
            _ => DialogColors::text(),
        }
    }

    fn on_command(&self, dialog: &NativeDialog, id: i32, notification: i32) -> bool {
        if self.loading.get() {
            return false;
        }
        let clicked = notification == 0;
        let changed = notification == n::EN_CHANGE
            && matches!(
                id,
                NAME_ID
                    | QUALITY_ID
                    | SIDE_OTHER_ID
                    | TEXT_ID
                    | PICTURE_ID
                    | SIZE_ID
                    | OPACITY_ID
                    | MARGIN_ID
                    | PATTERN_ID
                    | FOLDER_ID
            );
        let picked = notification == CBN_SELCHANGE && (COMBO_IDS.contains(&id) || id == UPSCALE_ID);
        let pressed = clicked
            && matches!(
                id,
                SAVE_PRESET_ID
                    | DELETE_PRESET_ID
                    | SHADOW_ID
                    | METADATA_ID
                    | KEEP_LOCATION_ID
                    | BROWSE_ID
                    | FOLDER_BROWSE_ID
                    | SAVE_SETTINGS_ID
            );
        if !(changed || picked || pressed) {
            return false;
        }
        self.notice.borrow_mut().take();
        match id {
            PRESET_ID => {
                let index = chosen(dialog, PRESET_ID);
                if self.model.borrow_mut().choose_preset(index) {
                    self.load(dialog);
                }
            }
            MARK_ID => self.change_mark(dialog),
            SIDE_ID | UPSCALE_ID => {
                self.read(dialog);
                {
                    let mut model = self.model.borrow_mut();
                    if id == SIDE_ID {
                        model.side_chosen();
                    } else {
                        model.upscale_chosen();
                    }
                }
                self.load(dialog);
            }
            SAVE_PRESET_ID => self.save_preset(dialog),
            DELETE_PRESET_ID => self.delete_preset(dialog),
            BROWSE_ID => self.browse(dialog),
            FOLDER_BROWSE_ID => self.browse_folder(dialog),
            SAVE_SETTINGS_ID => {
                self.read(dialog);
                let usable = self.model.borrow().error().is_none();
                if usable {
                    dialog.end_modal(SAVE_SETTINGS_ID);
                }
            }
            _ => {
                self.read(dialog);
                self.refresh(dialog);
            }
        }
        true
    }

    fn on_ok(&self, dialog: &NativeDialog) -> bool {
        self.read(dialog);
        self.model.borrow().error().is_none()
    }
}

/// The export options dialog: the native handle plus its content.
pub struct ExportOptionsDialog {
    native: NativeDialog,
    content: Rc<ExportOptionsContent>,
}

impl fmt::Debug for ExportOptionsDialog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExportOptionsDialog")
            .field("native", &self.native)
            .finish_non_exhaustive()
    }
}

impl ExportOptionsDialog {
    /// `files` picks the picture of a watermark, `questions` asks before a preset is replaced or deleted.
    pub fn new(
        request: ExportDialogRequest,
        chrome: Option<Rc<dyn NativeDialogChrome>>,
        files: Rc<dyn ShellFileDialog>,
        questions: Rc<dyn TaskDialogPort>,
    ) -> Self {
        let folders: Rc<dyn ShellFolderDialog> = Rc::new(NativeShellFolderDialog::new());
        let content = Rc::new(ExportOptionsContent::new(request, files, questions).with_folders(folders));
        let native = NativeDialog::with_chrome(content.clone(), chrome);
        Self { native, content }
    }

    pub fn native(&self) -> &NativeDialog {
        &self.native
    }

    pub fn content(&self) -> &Rc<ExportOptionsContent> {
        &self.content
    }

    /// The port's way in, with the system's file and question dialogs.
    pub fn prepare(
        request: ExportDialogRequest,
        chrome: Option<Rc<dyn NativeDialogChrome>>,
    ) -> PreparedDialog<Option<ExportDialogResult>> {
        let dialog = Self::new(
            request,
            chrome,
            Rc::new(NativeShellFileDialog::new()),
            Rc::new(NativeTaskDialogPort::new()),
        );
        let content = Rc::clone(&dialog.content);
        PreparedDialog::new(dialog.native, Box::new(move |id| content.result(id)))
    }
}
