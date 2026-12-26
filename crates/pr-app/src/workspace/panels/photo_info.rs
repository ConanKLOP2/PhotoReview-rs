//! Rust-only (no C# counterpart): the Info panel. Title, caption, creator, copyright, usage terms, city and country of
//! the photo on screen, or their names for a selection. A click on a row asks for the new value.
//!
//! The values are those the view model read for the badge. Only for a JPEG while writing into JPEG files is off, the
//! XMP inside it is read too, on a worker, and shown read-only where the sidecar says nothing. The same worker asks
//! whether the JPEG gets a sidecar at all: without one its rows are locked, so that no typed text is refused. For the
//! same reason the rows of a format that is never written are always locked.

use std::sync::Arc;

use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::metadata::{LabelNames, TextField, TextValues, sidecar_target, takes_settings, try_read_jpeg_xmp};
use pr_core::settings::metadata_settings::MetadataTemplate;

use crate::coordinators::latest_job::LatestJob;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::primitives::RectD;
use crate::localization::photo_info_texts;
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::library::shorten;
use crate::misc::app_log::AppLog;
use crate::viewmodels::main::{ChangeSet, MainViewModel, PhotoInfoRead, PhotoInfoTarget, Revisions, WorkspaceEvent};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// The item indexes. A field's row is `FIELD` plus its place in [`TextField::ALL`].
const TURN_ON: u32 = 0;
/// A note that is wrapped takes one id per row.
const NOTICE: [u32; 3] = [1, 3, 4];
const NOTE: [u32; 3] = [2, 5, 6];
const FIELD: u32 = 10;
const TEMPLATE_HEADING: u32 = 20;
const APPLY_TEMPLATE: u32 = 21;
/// A row of the template is `TEMPLATE` plus its field's place, like `FIELD`.
const TEMPLATE: u32 = 30;

/// Shown for a field without a value.
const EMPTY: &str = "—";

/// One field of the one photo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub field: TextField,
    pub values: Vec<String>,
    /// Only the XMP inside the JPEG holds them.
    pub in_file: bool,
    /// The shape in the document is not understood.
    pub refused: bool,
    /// A write would be refused: a JPEG that gets no sidecar, while writing into JPEG files is off.
    pub no_target: bool,
    /// Neither a JPEG nor a proprietary RAW: no switch makes it take a write.
    pub read_only: bool,
}

impl Row {
    pub fn editable(&self) -> bool {
        !self.in_file && !self.refused && !self.no_target && !self.read_only
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub enum Snapshot {
    /// No writer, or no photo: no items.
    #[default]
    Absent,
    /// The rating switch is off.
    Off,
    One {
        target: PhotoInfoTarget,
        read: PhotoInfoRead,
        rows: Vec<Row>,
        template: MetadataTemplate,
    },
    Many {
        target: PhotoInfoTarget,
        template: MetadataTemplate,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    TurnOn,
    Edit { target: PhotoInfoTarget, field: TextField },
    EditTemplate(TextField),
    ApplyTemplate(PhotoInfoTarget),
}

/// A worker's answer.
#[derive(Debug)]
pub struct Event {
    ticket: u64,
    text: Option<Arc<TextValues>>,
    no_target: bool,
}

/// The XMP inside the JPEG on screen.
#[derive(Debug, Default)]
pub struct State {
    /// Made when a JPEG first has to be read.
    job: Option<LatestJob<String>>,
    asked: Option<Asked>,
    reads: u64,
}

#[derive(Debug)]
struct Asked {
    folder_epoch: i64,
    photo: String,
    ticket: u64,
    answered: bool,
    found: Option<Arc<TextValues>>,
    no_target: bool,
}

impl State {
    /// How often a read of a JPEG was started.
    pub fn reads(&self) -> u64 {
        self.reads
    }

    fn answer(&self, folder_epoch: i64, photo: &str) -> Option<&Asked> {
        self.asked
            .as_ref()
            .filter(|asked| asked.folder_epoch == folder_epoch && asked.photo == photo)
    }

    fn cancel(&mut self) {
        if let Some(job) = &self.job {
            job.clear();
        }
        self.asked = None;
    }
}

/// The creators of one photo as one text.
pub(crate) fn joined(values: &[String]) -> String {
    values.join("; ")
}

/// `text` with its line breaks as spaces.
pub(crate) fn one_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn is_jpeg(photo: &str) -> bool {
    extension_in(JPEG_EXTENSIONS, get_extension(photo))
}

/// The JPEG whose own XMP the panel shows beside the sidecar: the one photo, while writing into JPEG files is off.
fn embedded_photo(vm: &MainViewModel) -> Option<String> {
    if !vm.rating_enabled() || vm.jpeg_switch_state() != Some(false) {
        return None;
    }
    vm.photo_info_target()?.photo.filter(|photo| is_jpeg(photo))
}

pub(crate) fn row(vm: &MainViewModel, photo: &str, field: TextField) -> Row {
    let text = vm.metadata_value(photo).text;
    let text = text.as_deref();
    let refused = text.is_some_and(|text| text.is_refused(field));
    let mut values = text.map(|text| text.get(field).to_vec()).unwrap_or_default();
    let mut in_file = false;
    // Nothing is held for another kind of file.
    let answer = (vm.jpeg_switch_state() == Some(false))
        .then(|| vm.panel_states().photo_info.answer(vm.folder_load_epoch(), photo))
        .flatten();
    if values.is_empty() && !refused {
        let embedded = answer.and_then(|answer| answer.found.as_deref());
        if let Some(found) = embedded.map(|embedded| embedded.get(field))
            && !found.is_empty()
        {
            values = found.to_vec();
            in_file = true;
        }
    }
    Row {
        field,
        values,
        in_file,
        refused,
        no_target: answer.is_some_and(|answer| answer.no_target),
        read_only: !is_jpeg(photo) && !takes_settings(photo),
    }
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    match vm.rating_switch_state() {
        None => return Snapshot::Absent,
        Some((false, _)) => return Snapshot::Off,
        Some((true, _)) => {}
    }
    let Some(target) = vm.photo_info_target() else {
        return Snapshot::Absent;
    };
    let template = vm.metadata_template().clone();
    let Some(photo) = &target.photo else {
        return Snapshot::Many { target, template };
    };
    let read = vm.photo_info_read(photo);
    let rows = TextField::ALL.into_iter().map(|field| row(vm, photo, field)).collect();
    Snapshot::One {
        target,
        read,
        rows,
        template,
    }
}

fn note(out: &mut PanelBuilder<'_>, indices: [u32; 3], text: String) {
    out.wrapped_label(indices, &text);
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Button { text, active: false }, enabled);
}

fn field_row(out: &mut PanelBuilder<'_>, index: u32, text: String, enabled: bool) {
    let rect = out.row(ROW);
    out.push(index, rect, ItemKind::Row { text }, enabled);
}

fn field_index(field: TextField) -> u32 {
    // Seven fields.
    FIELD + field.index() as u32
}

fn template_index(field: TextField) -> u32 {
    TEMPLATE + field.index() as u32
}

fn template_rows(out: &mut PanelBuilder<'_>, language: &str, target: &PhotoInfoTarget, template: &MetadataTemplate) {
    out.label(TEMPLATE_HEADING, photo_info_texts::template_heading(language));
    for field in MetadataTemplate::FIELDS {
        let label = photo_info_texts::field_label(language, field);
        let whole = joined(&template.values(field));
        let shown = if whole.is_empty() {
            EMPTY.to_owned()
        } else {
            shorten(&one_line(&whole))
        };
        let index = template_index(field);
        field_row(out, index, format!("{label}: {shown}"), true);
        if !whole.is_empty() {
            out.tooltip(index, whole);
        }
    }
    let text = photo_info_texts::apply_template(language, target.selected);
    button(out, APPLY_TEMPLATE, text, !template.is_empty());
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let language = out.language().to_owned();
    out.section(photo_info_texts::panel_title(&language));
    match snapshot {
        Snapshot::Absent => {}
        Snapshot::Off => {
            let text = out.text(WorkspaceText::TurnOnRatings);
            button(out, TURN_ON, text, true);
        }
        Snapshot::Many { target, .. } => {
            for field in TextField::ALL {
                let text = photo_info_texts::field_label(&language, field);
                field_row(out, field_index(field), text, true);
            }
            note(out, NOTE, photo_info_texts::selection_note(&language, target.selected));
        }
        Snapshot::One {
            read: PhotoInfoRead::Failed,
            ..
        } => note(out, NOTICE, photo_info_texts::not_read(&language)),
        Snapshot::One { read, rows, .. } => {
            for row in rows {
                let mut label = photo_info_texts::field_label(&language, row.field);
                let whole = joined(&row.values);
                let shown = if row.refused {
                    photo_info_texts::cannot_be_read_here(&language)
                } else if whole.is_empty() {
                    EMPTY.to_owned()
                } else {
                    shorten(&one_line(&whole))
                };
                if row.in_file {
                    label = format!("{label} ({})", photo_info_texts::in_the_file(&language));
                }
                let index = field_index(row.field);
                let enabled = *read == PhotoInfoRead::Known && row.editable();
                let line = format!("{label}: {shown}");
                field_row(out, index, line.clone(), enabled);
                if !whole.is_empty() {
                    out.tooltip(index, whole);
                } else if row.refused {
                    // The row may be cut off, and there is no value to show instead.
                    out.tooltip(index, line);
                }
            }
            if rows.iter().any(|row| row.in_file || row.no_target) {
                note(out, NOTE, photo_info_texts::turn_on_jpeg_writing(&language));
            }
        }
    }
    if let Snapshot::One { target, template, .. } | Snapshot::Many { target, template } = snapshot {
        template_rows(out, &language, target, template);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let clicked = || TextField::ALL.into_iter().find(|field| field_index(*field) == id.index);
    if let Snapshot::One { target, template, .. } | Snapshot::Many { target, template } = snapshot {
        if id.index == APPLY_TEMPLATE {
            return (!template.is_empty()).then(|| Action::ApplyTemplate(target.clone()));
        }
        if let Some(field) = MetadataTemplate::FIELDS
            .into_iter()
            .find(|field| template_index(*field) == id.index)
        {
            return Some(Action::EditTemplate(field));
        }
    }
    match snapshot {
        Snapshot::Absent => None,
        Snapshot::Off => (id.index == TURN_ON).then_some(Action::TurnOn),
        Snapshot::Many { target, .. } => clicked().map(|field| Action::Edit {
            target: target.clone(),
            field,
        }),
        Snapshot::One { target, read, rows, .. } => {
            let field = clicked()?;
            let editable = rows.iter().any(|row| row.field == field && row.editable());
            (*read == PhotoInfoRead::Known && editable).then(|| Action::Edit {
                target: target.clone(),
                field,
            })
        }
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        // The button of a switch that is on by now must not turn it off.
        Action::TurnOn if vm.rating_enabled() => ChangeSet::default(),
        Action::TurnOn => vm.toggle_rating(),
        Action::Edit { target, field } => vm.prompt_photo_text(target, *field),
        Action::EditTemplate(field) => vm.prompt_template_text(*field),
        Action::ApplyTemplate(target) => vm.apply_template_to(target),
    }
}

/// Reads the XMP inside the JPEG on screen, once while it stays the photo, and only while the panel is visible. It
/// never changes what is shown by itself; the answer does.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    let photo = embedded_photo(vm);
    let folder_epoch = vm.folder_load_epoch();
    let state = &mut vm.panel_states_mut().photo_info;
    let Some(photo) = photo else {
        state.cancel();
        return ChangeSet::default();
    };
    let held = state
        .asked
        .as_ref()
        .filter(|asked| asked.folder_epoch == folder_epoch && asked.photo == photo);
    if !visible {
        // An answer that is already there is kept.
        if held.is_none_or(|asked| !asked.answered) {
            state.cancel();
        }
        return ChangeSet::default();
    }
    if held.is_some() {
        return ChangeSet::default();
    }
    if state.job.is_none() {
        let job = reader(vm);
        vm.panel_states_mut().photo_info.job = Some(job);
    }
    let state = &mut vm.panel_states_mut().photo_info;
    let Some(job) = &state.job else {
        return ChangeSet::default();
    };
    let ticket = job.submit(photo.clone());
    state.reads = state.reads.wrapping_add(1);
    state.asked = Some(Asked {
        folder_epoch,
        photo,
        ticket,
        answered: false,
        found: None,
        no_target: false,
    });
    ChangeSet::default()
}

fn reader(vm: &MainViewModel) -> LatestJob<String> {
    let runner = vm.panel_runner();
    let send = vm.panel_sender();
    let files = vm.photo_info_files();
    LatestJob::new(
        "PhotoReviewRs.PhotoInfo",
        runner,
        move |photo: String, ticket, cancel| {
            if cancel.is_canceled() {
                return;
            }
            let (text, no_target) = catch_job(
                || {
                    // A folder that cannot be listed locks nothing: the write then says why it failed.
                    let no_target = matches!(sidecar_target(files.as_ref(), &photo), Ok(Err(_)));
                    // The label names play no part in the texts.
                    let text = match try_read_jpeg_xmp(files.as_ref(), &photo, &LabelNames::default()) {
                        Ok(values) => values.text,
                        Err(error) => {
                            AppLog::global().warn(&format!("Could not read the XMP inside '{photo}': {error}"));
                            None
                        }
                    };
                    (text, no_target)
                },
                |text| {
                    AppLog::global().error(&format!("Reading the XMP inside a JPEG failed: {text}"), None);
                    (None, false)
                },
            );
            send(WorkspaceEvent::PhotoInfo(Event {
                ticket,
                text,
                no_target,
            }));
        },
    )
}

pub fn handle_event(vm: &mut MainViewModel, event: Event) -> ChangeSet {
    let asked = vm.panel_states_mut().photo_info.asked.as_mut();
    let Some(asked) = asked.filter(|asked| asked.ticket == event.ticket) else {
        return ChangeSet::default();
    };
    asked.answered = true;
    asked.found = event.text;
    asked.no_target = event.no_target;
    if asked.found.is_none() && !asked.no_target {
        return ChangeSet::default();
    }
    vm.note_panel_data(PanelKind::PhotoInfo)
}
