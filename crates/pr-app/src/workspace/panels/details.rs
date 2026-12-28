//! Rust-only (no C# counterpart): what is known about the photo on screen: name, size, date, camera, lens, ISO, focal
//! length, aperture and shutter, one row each (step W6). The texts are those of the photo information line, whatever the
//! setting of that line says.

use pr_core::model::ExifInfoFields;

use crate::coordinators::presenter::photo_info::PhotoInfo;
use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::format::context::FormatContext;
use crate::viewmodels::format::exif::{ExifLine, format_exif};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;

/// The rows, in the order shown.
const FIELDS: [ExifInfoFields; 9] = [
    ExifInfoFields::FILE_NAME,
    ExifInfoFields::DIMENSIONS,
    ExifInfoFields::DATE_TAKEN,
    ExifInfoFields::CAMERA,
    ExifInfoFields::LENS,
    ExifInfoFields::ISO,
    ExifInfoFields::FOCAL_LENGTH,
    ExifInfoFields::APERTURE,
    ExifInfoFields::SHUTTER_SPEED,
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Empty without one photo on screen; a value the photo does not have has no row.
    pub rows: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action;

/// The rows of one photo.
pub fn rows_of(info: &PhotoInfo, ctx: &FormatContext<'_>) -> Vec<String> {
    let line = ExifLine {
        file_name: Some(&info.file_name),
        width: info.width,
        height: info.height,
        exif: info.exif.as_ref(),
        modified_local: None,
        raw_preview_width: 0,
        raw_preview_height: 0,
    };
    FIELDS
        .iter()
        .map(|&field| format_exif(field, &line, ctx))
        .filter(|row| !row.is_empty())
        .collect()
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    if vm.multi_view_visible() || !vm.has_images() {
        return Snapshot::default();
    }
    let Some(info) = vm.presenter().shown_photo_info() else {
        return Snapshot::default();
    };
    let mut rows = vm.with_ctx(|ctx| rows_of(&info, ctx));
    rows.extend(vm.video_detail_rows());
    Snapshot { rows }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelDetails));
    for (index, row) in (0..).zip(&snapshot.rows) {
        out.label(index, row.clone());
        // A long name or lens is cut off in the row.
        out.tooltip(index, row.clone());
    }
}

pub fn action(_outcome: &Outcome, _item: Option<RectD>, _snapshot: &Snapshot) -> Option<Action> {
    None
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}
