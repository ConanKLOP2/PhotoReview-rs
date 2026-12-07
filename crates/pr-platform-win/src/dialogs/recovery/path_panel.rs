//! Port of `RecoveryDialog.cs`: the details pane of the selected row (`BuildDetailsText`, `AppendPath`, `UpdateDetails`, `Relayout`, `StaticTextColor`, lines
//! 383-542), its layout (`LayoutDetails`, `PlacePathGroup`, lines 925-985) and the two path buttons (`Copy`, `ShowInExplorer`, `StartExplorer`, lines 798-839).
//! Unit W8-18u. Contract: `contracts/W8-18u.md`.
//! Read-only: the only OS effects are the clipboard seam and Explorer (`/select,"file"` or `"nearest existing folder"`); nothing here writes a file.
use std::cell::{Cell, RefCell};

use pr_app::misc::explorer::explorer_command;
use pr_app::presenters::recovery_filter::RecoveryTone;
use pr_app::presenters::recovery_presentation::RecoveryPathView;
use pr_app::presenters::recovery_window::RecoveryDetails;
use pr_app::presenters::recovery_window::RecoveryWindowPresenter;

use super::RecoveryContent;
use super::layout::{DetailsLayout, RecoveryLayoutBase};
use crate::dialogs::native::dialog::NativeDialog;

/// C# `Crlf`.
pub const CRLF: &str = "\r\n";

/// State of the details pane (C# `_verdictTone`, `_sourceTone`, `_destinationTone`, `_sourcePath`, `_destinationPath` and the five layout flags).
#[derive(Debug)]
pub struct DetailsState {
    /// The layout flags (`_hasDetails`, `_errorVisible`, `_sourceVisible`, `_destinationVisible`, `_noDestinationVisible`).
    pub(super) layout: Cell<DetailsLayout>,
    /// C# `_verdictTone`.
    pub(super) verdict_tone: Cell<RecoveryTone>,
    /// C# `_sourceTone`.
    pub(super) source_tone: Cell<RecoveryTone>,
    /// C# `_destinationTone`.
    pub(super) destination_tone: Cell<RecoveryTone>,
    /// C# `_sourcePath`: the path the Source "Copy path" / "Show in Explorer" act on (empty = none shown).
    pub(super) source_path: RefCell<String>,
    /// C# `_destinationPath`.
    pub(super) destination_path: RefCell<String>,
}

impl DetailsState {
    /// Nothing shown, neutral tones, empty paths.
    pub fn new() -> Self {
        Self {
            layout: Cell::new(DetailsLayout::default()),
            verdict_tone: Cell::new(RecoveryTone::Neutral),
            source_tone: Cell::new(RecoveryTone::Neutral),
            destination_tone: Cell::new(RecoveryTone::Neutral),
            source_path: RefCell::new(String::new()),
            destination_path: RefCell::new(String::new()),
        }
    }

    /// The five layout flags.
    pub fn layout(&self) -> DetailsLayout {
        self.layout.get()
    }
}

impl Default for DetailsState {
    fn default() -> Self {
        Self::new()
    }
}

/// C# `BuildDetailsText(details)` (lines 386-416), pure. `action_label` is `Tr.RecoveryDetailAction` (`RECOVERY_DETAIL_ACTION`). Text, in order, all line
/// breaks `\r\n`: `explain_text`; when `action_text` is non-empty: blank line, `"{action_label}: {action_text}"`; when `source_visible` and `source` is `Some`:
/// the path block; the same for the destination; when `group_members` is `Some`: blank line, `group_heading` (empty when `None`), then per member a blank
/// line and `status`, `source`, `destination` on three lines. A path block (`AppendPath`): blank line, `title`; `now_text` on its own line when non-empty;
/// `journal_text` when non-empty; `note` when `Some` and non-empty.
pub fn build_details_text(details: &RecoveryDetails, action_label: &str) -> String {
    let mut text = details.explain_text.clone();
    if !details.action_text.is_empty() {
        text.push_str(CRLF);
        text.push_str(CRLF);
        text.push_str(action_label);
        text.push_str(": ");
        text.push_str(&details.action_text);
    }
    fn append(text: &mut String, p: &RecoveryPathView) {
        text.push_str(CRLF);
        text.push_str(CRLF);
        text.push_str(&p.title);
        if !p.now_text.is_empty() {
            text.push_str(CRLF);
            text.push_str(&p.now_text);
        }
        if !p.journal_text.is_empty() {
            text.push_str(CRLF);
            text.push_str(&p.journal_text);
        }
        if let Some(note) = p.note.as_deref().filter(|n| !n.is_empty()) {
            text.push_str(CRLF);
            text.push_str(note);
        }
    }
    if details.source_visible {
        if let Some(p) = &details.source {
            append(&mut text, p);
        }
    }
    if details.destination_visible {
        if let Some(p) = &details.destination {
            append(&mut text, p);
        }
    }
    if let Some(members) = &details.group_members {
        text.push_str(CRLF);
        text.push_str(CRLF);
        text.push_str(details.group_heading.as_deref().unwrap_or(""));
        for m in members {
            text.push_str(CRLF);
            text.push_str(CRLF);
            text.push_str(&m.status);
            text.push_str(CRLF);
            text.push_str(&m.source);
            text.push_str(CRLF);
            text.push_str(&m.destination);
        }
    }
    text
}

/// The C# `UpdateDetails()` (lines 437-522), see the contract 18u rule 2: the pane for ONE selected row, or hidden for none / several.
pub fn update_details(content: &RecoveryContent, dialog: &NativeDialog) {
    use super::layout::*;
    if dialog.item(LIST_ID) == 0 {
        return;
    }
    let selected = super::list::single_selected(content, dialog);
    let mut state = DetailsLayout {
        has_details: selected.is_some(),
        ..DetailsLayout::default()
    };
    dialog.show_item(DETAILS_EMPTY_ID, selected.is_none());
    dialog.show_item(VERDICT_LABEL_ID, selected.is_some());
    dialog.show_item(VERDICT_BADGE_ID, selected.is_some());
    dialog.show_item(DETAILS_ID, selected.is_some());
    let Some(i) = selected else {
        content.details.layout.set(state);
        content.details.source_path.borrow_mut().clear();
        content.details.destination_path.borrow_mut().clear();
        for id in [
            ERROR_ID,
            SOURCE_TITLE_ID,
            SOURCE_STATUS_ID,
            SOURCE_PATH_ID,
            COPY_SOURCE_ID,
            SHOW_SOURCE_ID,
            DESTINATION_TITLE_ID,
            DESTINATION_STATUS_ID,
            DESTINATION_PATH_ID,
            COPY_DESTINATION_ID,
            SHOW_DESTINATION_ID,
            NO_DESTINATION_ID,
        ] {
            dialog.show_item(id, false);
        }
        dialog.set_item_text(DETAILS_ID, "");
        relayout(content, dialog);
        return;
    };
    let details = {
        let p = content.presenter.borrow();
        RecoveryWindowPresenter::details(&p.rows()[i], &content.texts.texts())
    };
    state.has_details = true;
    state.error_visible = details.error_visible;
    state.source_visible = details.source_visible && details.source.is_some();
    state.destination_visible = details.destination_visible && details.destination.is_some();
    state.no_destination_visible = details.no_destination_visible;
    content.details.verdict_tone.set(details.verdict_tone);
    dialog.set_item_text(VERDICT_BADGE_ID, &details.verdict_text);
    dialog.set_item_text(ERROR_ID, &details.error_text);
    dialog.show_item(ERROR_ID, state.error_visible);
    for (shown, path, tone, group, view) in [
        (
            state.source_visible,
            &content.details.source_path,
            &content.details.source_tone,
            SOURCE_GROUP,
            details.source.as_ref(),
        ),
        (
            state.destination_visible,
            &content.details.destination_path,
            &content.details.destination_tone,
            DESTINATION_GROUP,
            details.destination.as_ref(),
        ),
    ] {
        if let Some(v) = view.filter(|_| shown) {
            *path.borrow_mut() = v.path.clone();
            dialog.set_item_text(group.status, &v.status_text);
            dialog.set_item_text(group.path, &v.path);
            tone.set(v.status_tone);
        } else {
            path.borrow_mut().clear();
        }
        for id in [group.title, group.status, group.path, group.copy, group.show] {
            dialog.show_item(id, shown);
        }
    }
    dialog.show_item(NO_DESTINATION_ID, state.no_destination_visible);
    dialog.set_item_text(
        DETAILS_ID,
        &build_details_text(&details, &content.texts.text(pr_l10n::keys::RECOVERY_DETAIL_ACTION)),
    );
    content.details.layout.set(state);
    relayout(content, dialog);
}

/// Rust-only (pure): whether `line_count` lines of `line_height` px overflow a text area `text_height` px high. A line height of `0` or less never does.
pub fn details_needs_scroll(line_count: i32, text_height: i32, line_height: i32) -> bool {
    line_height > 0 && line_count > text_height.max(0) / line_height
}

/// Rust-only (PARITY `X-dialogs-scrollbar-theme`; the C# box always shows its disabled bar): the details box shows its vertical scroll bar only when the text
/// overflows. Order matters: hide the bar, so the text wraps at the full width; measure (`EM_GETLINECOUNT` against the `EM_GETRECT` height); show it again
/// only on overflow. Windows never re-shows a bar hidden this way by itself, so this runs after every layout. A box that now fits is scrolled back to the top.
/// The two path boxes follow the same rule (PARITY `D-ui-recovery-path-box`): a path cut by the six-line or window limit can be scrolled to its file name.
pub fn update_details_scroll_bar(dialog: &NativeDialog) {
    use super::layout::{DESTINATION_PATH_ID, DETAILS_ID, SOURCE_PATH_ID};
    for id in [SOURCE_PATH_ID, DESTINATION_PATH_ID, DETAILS_ID] {
        update_scroll_bar(dialog, id);
    }
}

/// [`update_details_scroll_bar`] for one multiline box.
fn update_scroll_bar(dialog: &NativeDialog, id: i32) {
    use crate::win32::dialog_native::{EM_GETRECT, user32};
    const EM_LINESCROLL: u32 = 0x00B6;
    const EM_GETLINECOUNT: u32 = 0x00BA;
    const EM_GETFIRSTVISIBLELINE: u32 = 0x00CE;
    let edit = dialog.item(id);
    if edit == 0 {
        return;
    }
    user32::show_vertical_scroll_bar(edit, false);
    let mut rect = crate::win32::structs::Rect::default();
    // SAFETY: EM_GETRECT writes one RECT into the live local `rect` during this synchronous call.
    unsafe { user32::send_message(edit, EM_GETRECT, 0, std::ptr::from_mut(&mut rect) as isize) };
    // SAFETY: EM_GETLINECOUNT takes no arguments.
    let lines = unsafe { user32::send_message(edit, EM_GETLINECOUNT, 0, 0) };
    let text_height = rect.bottom.wrapping_sub(rect.top);
    if details_needs_scroll(
        i32::try_from(lines).unwrap_or(i32::MAX),
        text_height,
        dialog.line_height(),
    ) {
        user32::show_vertical_scroll_bar(edit, true);
        return;
    }
    // SAFETY: EM_GETFIRSTVISIBLELINE takes no arguments.
    let first = unsafe { user32::send_message(edit, EM_GETFIRSTVISIBLELINE, 0, 0) };
    if first > 0 {
        // SAFETY: EM_LINESCROLL carries two integers (columns, lines).
        unsafe { user32::send_message(edit, EM_LINESCROLL, 0, -first) };
    }
}

/// C# `Relayout()`: `dialog.run_layout()` when the dialog is initialised (`ListState::initialized`).
pub fn relayout(content: &RecoveryContent, dialog: &NativeDialog) {
    if content.list.initialized.get() {
        dialog.run_layout();
    }
}

/// Pure core of C# `StaticTextColor(id)` (lines 532-542), the three tones being the dialog state: `VERDICT_BADGE_ID` / `SOURCE_STATUS_ID` / `DESTINATION_STATUS_ID` =
/// `to_color_ref` of the verdict / source / destination tone; `ERROR_ID` = palette key `Dark.ErrorText`; `SUMMARY_ID`, `CHECK_STATUS_ID` =
/// `DialogColors::text_secondary()`; `VERDICT_LABEL_ID`, `FILTER_EMPTY_ID`, `DETAILS_EMPTY_ID`, `NO_DESTINATION_ID` = palette key `Dark.TextMuted`;
/// `SOURCE_PATH_ID`, `DESTINATION_PATH_ID`, `DETAILS_ID` = `DialogColors::text_strong()`; anything else `DialogColors::text()`. A missing palette key falls
/// back to `DialogColors::text()` (never a panic).
pub fn text_color_for(id: i32, verdict: RecoveryTone, source: RecoveryTone, destination: RecoveryTone) -> u32 {
    use super::layout::*;
    use crate::dialogs::native::chrome::DialogColors;
    match id {
        VERDICT_BADGE_ID => super::list::to_color_ref(verdict),
        SOURCE_STATUS_ID => super::list::to_color_ref(source),
        DESTINATION_STATUS_ID => super::list::to_color_ref(destination),
        ERROR_ID => DialogColors::from_key("Dark.ErrorText").unwrap_or_else(DialogColors::text),
        SUMMARY_ID | CHECK_STATUS_ID => DialogColors::text_secondary(),
        VERDICT_LABEL_ID | FILTER_EMPTY_ID | DETAILS_EMPTY_ID | NO_DESTINATION_ID => {
            DialogColors::from_key("Dark.TextMuted").unwrap_or_else(DialogColors::text)
        }
        SOURCE_PATH_ID | DESTINATION_PATH_ID | DETAILS_ID => DialogColors::text_strong(),
        _ => DialogColors::text(),
    }
}

/// C# `StaticTextColor(id)`: `text_color_for(id, ..)` with the three tones stored in `DetailsState`.
pub fn static_text_color(content: &RecoveryContent, _dialog: &NativeDialog, id: i32) -> u32 {
    text_color_for(
        id,
        content.details.verdict_tone.get(),
        content.details.source_tone.get(),
        content.details.destination_tone.get(),
    )
}

/// The five control ids of one path group (title, status, path box, Copy, Show).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathGroupIds {
    /// `SOURCE_TITLE_ID` / `DESTINATION_TITLE_ID`.
    pub title: i32,
    /// `SOURCE_STATUS_ID` / `DESTINATION_STATUS_ID`.
    pub status: i32,
    /// `SOURCE_PATH_ID` / `DESTINATION_PATH_ID`.
    pub path: i32,
    /// `COPY_SOURCE_ID` / `COPY_DESTINATION_ID`.
    pub copy: i32,
    /// `SHOW_SOURCE_ID` / `SHOW_DESTINATION_ID`.
    pub show: i32,
}

/// The source group ids.
pub const SOURCE_GROUP: PathGroupIds = PathGroupIds {
    title: super::layout::SOURCE_TITLE_ID,
    status: super::layout::SOURCE_STATUS_ID,
    path: super::layout::SOURCE_PATH_ID,
    copy: super::layout::COPY_SOURCE_ID,
    show: super::layout::SHOW_SOURCE_ID,
};

/// The destination group ids.
pub const DESTINATION_GROUP: PathGroupIds = PathGroupIds {
    title: super::layout::DESTINATION_TITLE_ID,
    status: super::layout::DESTINATION_STATUS_ID,
    path: super::layout::DESTINATION_PATH_ID,
    copy: super::layout::COPY_DESTINATION_ID,
    show: super::layout::SHOW_DESTINATION_ID,
};

/// C# `LayoutDetails(x, top, width, bottom)` (lines 925-965): the centred "details empty" static always; when `!details.has_details` stop; verdict label and
/// badge; the error static when `error_visible`; the source group when `source_visible`; the destination group when `destination_visible`; the "no
/// destination" static when `no_destination_visible`; `DETAILS_ID` takes the rest (`max(Dy(30), bottom - y)`).
pub fn layout_details(
    base: &dyn RecoveryLayoutBase,
    details: DetailsLayout,
    x: i32,
    top: i32,
    width: i32,
    bottom: i32,
) {
    use super::layout::*;
    let lh = base.line_height();
    let empty_h = base.measure_item_height(DETAILS_EMPTY_ID, width);
    base.place(
        DETAILS_EMPTY_ID,
        x,
        top.wrapping_add((bottom.wrapping_sub(top).wrapping_sub(empty_h) / 2).max(0)),
        width,
        empty_h,
    );
    if !details.has_details {
        return;
    }
    let mut y = top;
    let h = lh;
    let verdict_width = base.measure_text_width(&base.get_item_text(VERDICT_LABEL_ID));
    base.place(VERDICT_LABEL_ID, x, y, verdict_width.wrapping_add(base.dx(2)), h);
    base.place(
        VERDICT_BADGE_ID,
        x.wrapping_add(verdict_width).wrapping_add(base.dx(8)),
        y,
        base.dx(40)
            .max(width.wrapping_sub(verdict_width).wrapping_sub(base.dx(8))),
        h,
    );
    y = y.wrapping_add(lh).wrapping_add(base.dy(6));
    if details.error_visible {
        let eh = base.measure_item_height(ERROR_ID, width);
        base.place(ERROR_ID, x, y, width, eh);
        y = y.wrapping_add(eh).wrapping_add(base.dy(6));
    }
    // Rust-only: the path boxes share what is left, so that a grown box never pushes the details box (at least `dy(30)`) under the buttons. A box that needs
    // less than half leaves the rest to the other one; when both needs do not fit, the gap below each group shrinks from `dy(8)` to `dy(4)` first.
    let groups: Vec<PathGroupIds> = [
        details.source_visible.then_some(SOURCE_GROUP),
        details.destination_visible.then_some(DESTINATION_GROUP),
    ]
    .into_iter()
    .flatten()
    .collect();
    let needs: Vec<i32> = groups.iter().map(|ids| path_box_need(base, width, *ids)).collect();
    let count = i32::try_from(groups.len()).unwrap_or(0);
    let no_destination = if details.no_destination_visible {
        base.measure_item_height(NO_DESTINATION_ID, width)
            .wrapping_add(base.dy(6))
    } else {
        0
    };
    let overhead = lh.wrapping_add(base.dy(3)).wrapping_add(base.dy(8));
    let mut free = bottom
        .wrapping_sub(y)
        .wrapping_sub(no_destination)
        .wrapping_sub(base.dy(30))
        .wrapping_sub(overhead.wrapping_mul(count));
    let mut below = base.dy(8);
    if needs.iter().sum::<i32>() > free {
        free = free.wrapping_add(base.dy(8).wrapping_sub(base.dy(4)).wrapping_mul(count));
        below = base.dy(4);
    }
    for (i, ids) in groups.iter().enumerate() {
        let rest = needs.get(i + 1).copied();
        let share = match rest {
            Some(other) => free.wrapping_sub(other).max(free / 2),
            None => free,
        };
        let height = fit_path_box(base, needs[i], share);
        free = free.wrapping_sub(height);
        y = place_path_group_at(base, x, y, width, *ids, height, below);
    }
    if details.no_destination_visible {
        let nh = base.measure_item_height(NO_DESTINATION_ID, width);
        base.place(NO_DESTINATION_ID, x, y, width, nh);
        y = y.wrapping_add(nh).wrapping_add(base.dy(6));
    }
    base.place(DETAILS_ID, x, y, width, bottom.wrapping_sub(y).max(base.dy(30)));
}

/// C# `PlacePathGroup(x, y, width, ...)` (lines 967-985): returns the next `y`. The path box height is `min(max(wrapped + Dy(4), FieldHeight), 6 * LineHeight
/// + Dy(4))` (NOT `i32::clamp`: it panics when `min > max`, R0003; C# `Math.Clamp` would throw too, but the bounds can not cross by construction).
pub fn place_path_group(base: &dyn RecoveryLayoutBase, x: i32, y: i32, width: i32, ids: PathGroupIds) -> i32 {
    let height = path_box_need(base, width, ids);
    place_path_group_at(base, x, y, width, ids, height, base.dy(8))
}

/// The width of a path box: the pane without the two buttons and their gaps, at least `dx(60)`.
fn path_box_width(base: &dyn RecoveryLayoutBase, width: i32, ids: PathGroupIds) -> i32 {
    base.dx(60).max(
        width
            .wrapping_sub(base.button_width(&[ids.copy, ids.show]).wrapping_mul(2))
            .wrapping_sub(base.dx(4).wrapping_mul(2)),
    )
}

/// The height the path box wants. Rust-only (PARITY `D-ui-recovery-path-box`): `wrapped` is the height of the lines the EDIT itself makes; the C# measure
/// cannot break a path, so its box is one line high and the rest of the path is cut off.
fn path_box_need(base: &dyn RecoveryLayoutBase, width: i32, ids: PathGroupIds) -> i32 {
    let wrapped = base.edit_text_height(ids.path, path_box_width(base, width, ids));
    (wrapped.wrapping_add(base.dy(4)).max(super::layout::field_height(base)))
        .min(base.line_height().wrapping_mul(6).wrapping_add(base.dy(4)))
}

/// Rust-only: `need` when it fits in `share`, else the lines that fit whole plus `dy(4)` for the border, never below one field.
fn fit_path_box(base: &dyn RecoveryLayoutBase, need: i32, share: i32) -> i32 {
    if need <= share {
        return need;
    }
    let line = base.line_height().max(1);
    (share.wrapping_sub(base.dy(4)) / line)
        .wrapping_mul(line)
        .wrapping_add(base.dy(4))
        .max(super::layout::field_height(base))
}

/// Places one path group with a box `path_h` high and `below` pixels under it; returns the next `y`.
fn place_path_group_at(
    base: &dyn RecoveryLayoutBase,
    x: i32,
    y: i32,
    width: i32,
    ids: PathGroupIds,
    path_h: i32,
    below: i32,
) -> i32 {
    let title_width = base.measure_text_width(&base.get_item_text(ids.title));
    let gap = base.dx(4);
    let title_h = base.line_height();
    let status_h = base.line_height();
    base.place(ids.title, x, y, title_width.wrapping_add(base.dx(2)), title_h);
    base.place(
        ids.status,
        x.wrapping_add(title_width).wrapping_add(base.dx(10)),
        y,
        base.dx(40)
            .max(width.wrapping_sub(title_width).wrapping_sub(base.dx(10))),
        status_h,
    );
    let py = y.wrapping_add(base.line_height()).wrapping_add(base.dy(3));
    let buttons_w = base.button_width(&[ids.copy, ids.show]);
    let path_w = path_box_width(base, width, ids);
    base.place(ids.path, x, py, path_w, path_h);
    base.place(
        ids.copy,
        x.wrapping_add(path_w).wrapping_add(gap),
        py,
        buttons_w,
        super::layout::button_height(base),
    );
    base.place(
        ids.show,
        x.wrapping_add(path_w)
            .wrapping_add(gap)
            .wrapping_add(buttons_w)
            .wrapping_add(gap),
        py,
        buttons_w,
        super::layout::button_height(base),
    );
    py.wrapping_add(path_h).wrapping_add(below)
}

/// C# `Copy(path)`: a non-empty path goes to the `copy` seam; the result is ignored (a busy clipboard still lets the user select the text and press Ctrl+C).
pub fn copy(content: &RecoveryContent, path: &str) {
    if !path.is_empty() {
        let _ = (content.copy)(path);
    }
}

/// Pure core of C# `ShowInExplorer` (lines 807-834): `None` for a blank path; `Some("/select,\"{path}\"")` when `file_exists(path)`; else
/// `nearest_existing_folder(path, directory_exists)` -> `Some("\"{folder}\"")`, or `None` when there is no existing ancestor.
pub fn explorer_arguments(
    path: &str,
    file_exists: &dyn Fn(&str) -> bool,
    directory_exists: &dyn Fn(&str) -> bool,
) -> Option<String> {
    if path.trim().is_empty() {
        return None;
    }
    if file_exists(path) {
        return Some(format!("/select,\"{path}\""));
    }
    pr_app::presenters::recovery_presentation::nearest_existing_folder(path, directory_exists)
        .map(|p| format!("\"{p}\""))
}

/// C# `ShowInExplorer(path)`: `explorer_arguments` with the real file system (`std::fs::metadata`, read-only), then the `explorer` seam; `Err(message)` ->
/// `actions::notify(RECOVERY_EXPLORER_FAILED_TITLE, message, warning = true)`.
pub fn show_in_explorer(content: &RecoveryContent, dialog: &NativeDialog, path: &str) {
    let args = explorer_arguments(path, &|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()), &|p| {
        std::fs::metadata(p).is_ok_and(|m| m.is_dir())
    });
    if let Some(a) = args {
        if let Err(e) = (content.explorer)(&a) {
            super::actions::notify(
                content,
                dialog,
                &content.texts.text(pr_l10n::keys::RECOVERY_EXPLORER_FAILED_TITLE),
                &e,
                true,
            );
        }
    }
}

/// C# `StartExplorer(arguments)`: `explorer.exe` (full path, `pr_app::misc::explorer`) with the argument string passed VERBATIM (`raw_arg`: the quotes of
/// `/select,"C:\a b\x.jpg"` must reach Explorer unchanged); the child is not waited for. A failed spawn is `Err(e.to_string())`.
pub fn start_explorer(arguments: &str) -> Result<(), String> {
    explorer_command(arguments).spawn().map(drop).map_err(|e| e.to_string())
}
