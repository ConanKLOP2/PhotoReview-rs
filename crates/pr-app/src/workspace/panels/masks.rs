//! Rust-only (no C# counterpart): the Masks panel of Develop: the buttons that add a gradient, a radial or a brush mask,
//! the list of the masks with on/off and delete, and, while the tool is open, the values of the selected one, for a brush
//! those of the next stroke too. The button of the spot tool is here too, with the switches of the selected spot. The
//! handles, the painting and the colour picking on the photo are [`super::mask_overlay`]. A mask can be limited by
//! brightness or by colour, and a button each adds such a mask of the whole photo, which has no handles and no Invert of
//! its own.
//!
//! With the AI tools connected two more buttons select the subject or the sky; under them are the question about a
//! missing model, the progress of a job and what it said. A picture mask of theirs can be made again.

use pr_core::edit::local::{
    BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, LOCAL_FEATHER_MAX, MAX_RANGE_COLORS, PictureOrigin, RANGE_VALUE_MAX, Range,
    RangeKind, Shape, SpotMode,
};
use pr_imaging::develop::spot::{FEATHER_DEFAULT, OPACITY_MAX};

use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::range_texts::{self, RangeText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{
    AiPanelView, BrushSettings, BrushValue, ChangeSet, MASK_PARAMS, MainViewModel, MaskKind, MaskTool, MaskValue,
    RangeChoice, RangeValue, Revisions, SpotValue, mask_param_range, mask_tone_value,
};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::{ShellSnapshot, edit_rows};
use crate::workspace::scene::ItemKind;

/// The item codes; those of a row or a slider add its index.
const ADD_LINEAR_CODE: u32 = 1;
const ADD_RADIAL_CODE: u32 = 2;
const INVERT_CODE: u32 = 3;
const OVERLAY_CODE: u32 = 4;
const DONE_CODE: u32 = 5;
const FEATHER_CODE: u32 = 6;
const FEATHER_LABEL_CODE: u32 = 7;
const SELECT_CODE: u32 = 16;
const ON_CODE: u32 = 32;
const DELETE_CODE: u32 = 48;
const TONE_LABEL_CODE: u32 = 64;
const TONE_CODE: u32 = 80;
const SPOT_CODE: u32 = 100;
const SPOT_COUNT_CODE: u32 = 101;
const SPOT_HEAL_CODE: u32 = 102;
const SPOT_CLONE_CODE: u32 = 103;
const SPOT_DELETE_CODE: u32 = 104;
const SPOT_FEATHER_CODE: u32 = 105;
const SPOT_FEATHER_LABEL_CODE: u32 = 106;
const SPOT_OPACITY_CODE: u32 = 107;
const SPOT_OPACITY_LABEL_CODE: u32 = 108;
const ADD_BRUSH_CODE: u32 = 120;
const BRUSH_ERASE_CODE: u32 = 121;
const BRUSH_SIZE_CODE: u32 = 122;
const BRUSH_SIZE_LABEL_CODE: u32 = 123;
const BRUSH_SOFTNESS_CODE: u32 = 124;
const BRUSH_SOFTNESS_LABEL_CODE: u32 = 125;
const BRUSH_FLOW_CODE: u32 = 126;
const BRUSH_FLOW_LABEL_CODE: u32 = 127;
const ADD_LUMA_CODE: u32 = 130;
const LIMIT_LABEL_CODE: u32 = 131;
const LIMIT_NONE_CODE: u32 = 132;
const LIMIT_LUMA_CODE: u32 = 133;
const RANGE_INVERT_CODE: u32 = 134;
const RANGE_LABEL_CODE: u32 = 135;
const RANGE_CODE: u32 = 139;
const ADD_COLOR_CODE: u32 = 150;
const LIMIT_COLOR_CODE: u32 = 151;
const COLOR_PICK_CODE: u32 = 152;
const COLOR_ADD_CODE: u32 = 153;
const COLOR_HINT_CODE: u32 = 154;
/// The further rows of the hint.
const COLOR_HINT_MORE: [u32; 2] = [170, 171];
const TOLERANCE_LABEL_CODE: u32 = 155;
const TOLERANCE_CODE: u32 = 156;
const SWATCH_CODE: u32 = 160;
/// One past the last swatch.
const SWATCH_END: u32 = 165;

const SUBJECT_CODE: u32 = 180;
const SKY_CODE: u32 = 181;
pub(super) const DOWNLOAD_CODE: u32 = 182;
pub(super) const INSTALL_CODE: u32 = 183;
pub(super) const AI_CANCEL_CODE: u32 = 184;
const REMAKE_CODE: u32 = 185;
/// The first of the three rows of each wrapped text.
const CORRECT_CODE: u32 = 186;
const STALE_CODE: u32 = 189;
const PROGRESS_CODE: u32 = 192;
const NOTE_CODE: u32 = 195;
/// Three rows for each line of the question about a model.
const OFFER_CODE: u32 = 200;

const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// One mask of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub on: bool,
    pub selected: bool,
}

/// The brush of a selected brush mask: the text and the value of each slider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brush {
    pub erase: bool,
    pub size: (String, i32),
    pub softness: (String, i32),
    pub flow: (String, i32),
}

/// Which limit of a mask is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub none: bool,
    pub luminance: bool,
    pub color: bool,
}

/// The values of a colour range.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorRows {
    /// Red, green, blue.
    pub swatches: Vec<[u8; 3]>,
    /// The text and the value.
    pub tolerance: (String, i32),
    pub picking: bool,
    pub adding: bool,
}

/// The range of the selected mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeRows {
    pub invert: bool,
    /// The text and the value of each of [`RangeValue::ALL`]; `None` but for a luminance range.
    pub luminance: Option<[(String, i32); 4]>,
    /// `None` but for a colour range.
    pub color: Option<ColorRows>,
}

/// The values of the selected mask, while the tool is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub index: usize,
    /// `None` for a mask of the whole photo.
    pub invert: Option<bool>,
    /// `None` for a mask of the whole photo.
    pub limit: Option<Limit>,
    pub range: Option<RangeRows>,
    /// The text and the value; `None` but for a radial mask.
    pub feather: Option<(String, i32)>,
    /// `None` but for a brush mask.
    pub brush: Option<Brush>,
    /// The text and the value of each of [`MASK_PARAMS`].
    pub tones: Vec<(String, i32)>,
    /// `None` but for a picture mask.
    pub picture: Option<PictureRows>,
}

/// A mask made by a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureRows {
    /// It was made from a frame of another size than the one on screen.
    pub stale: bool,
}

/// The selected spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedSpot {
    pub index: usize,
    pub mode: SpotMode,
    /// The text and the value.
    pub feather: (String, i32),
    pub opacity: (String, i32),
}

/// The open spot tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spotting {
    /// The number of spots and the limit.
    pub count: String,
    pub selected: Option<SelectedSpot>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe.
    pub target: Option<Target>,
    pub rows: Vec<Row>,
    pub selected: Option<Selected>,
    /// `None` while the spot tool is closed.
    pub spotting: Option<Spotting>,
    /// Whether the overlay is shown; `None` while the tool is closed.
    pub overlay: Option<bool>,
    /// `None` without the AI tools.
    pub ai: Option<AiPanelView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Add(MaskKind),
    Select(usize),
    On(usize),
    Delete(usize),
    Invert(usize),
    /// Limits the mask by brightness or by colour, or takes its range away.
    Limit(usize, RangeChoice),
    RangeInvert(usize),
    /// Starts or stops picking colours on the photo.
    ColorPick,
    ColorAdd,
    /// Takes the colour number `.1` out of the range of the mask `.0`.
    ColorRemove(usize, usize),
    Set(usize, MaskValue, i32),
    Drag(usize, MaskValue, i32),
    /// The drag ended at the value; `None` when there is no release position.
    DragEnd(Option<(usize, MaskValue, i32)>),
    /// A value of the brush. No edit, so a drag of its slider has no step and no end.
    BrushSet(BrushValue, i32),
    BrushErase,
    Overlay,
    Done,
    /// Selects the subject or the sky with a model.
    SelectAi(PictureOrigin),
    /// Agrees to the download the panel asks about.
    AiDownload,
    AiInstall,
    AiCancel,
    /// Makes the picture mask anew.
    Remake(usize),
    /// Opens or closes the spot tool.
    Spot,
    SpotMode(usize, SpotMode),
    SpotDelete(usize),
    SpotSet(usize, SpotValue, i32),
    SpotDrag(usize, SpotValue, i32),
    /// As [`Command::DragEnd`].
    SpotDragEnd(Option<(usize, SpotValue, i32)>),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((_, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let masks = vm.masks();
    let tool = vm.mask_tool();
    let spot_count = vm.spots().len();
    let spot = vm.selected_spot();
    let brush = vm.brush();
    let frame = vm
        .presenter()
        .uncropped_size()
        .and_then(|(width, height)| Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?)));
    let spotting = tool.filter(|tool| tool.spots).map(|_| {
        vm.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let value = |text, value: i32| {
                let name = workspace_texts::text_for(code, text);
                (format!("{name} {value}"), value)
            };
            Spotting {
                count: workspace_texts::spot_count(code, spot_count),
                selected: spot.map(|(index, spot)| SelectedSpot {
                    index,
                    mode: spot.mode,
                    feather: value(WorkspaceText::MaskFeather, spot.feather),
                    opacity: value(WorkspaceText::SpotOpacity, spot.opacity),
                }),
            }
        })
    });
    // The selection of the spot and Remove tools is not one of a mask.
    let mask_tool = tool.filter(|tool| !tool.spots && !tool.removing);
    let (rows, selected) = vm.with_ctx(|ctx| {
        let code = ctx.texts.code();
        let rows: Vec<Row> = masks
            .iter()
            .enumerate()
            .map(|(at, mask)| Row {
                name: match mask.shape {
                    Shape::Brush { .. } => workspace_texts::brush_name(code, at + 1),
                    Shape::Radial { .. } => workspace_texts::mask_name(code, true, at + 1),
                    Shape::All if is_luminance(mask.range.as_ref()) => range_texts::mask_name(code, at + 1),
                    Shape::All if is_color(mask.range.as_ref()) => range_texts::color_mask_name(code, at + 1),
                    Shape::Picture(ref picture) => ai_texts::mask_name(code, picture.origin, at + 1),
                    Shape::Linear { .. } | Shape::All => workspace_texts::mask_name(code, false, at + 1),
                },
                on: mask.on,
                selected: mask_tool.is_some_and(|tool| tool.selected == at),
            })
            .collect();
        let selected = mask_tool.and_then(|tool| {
            let mask = masks.get(tool.selected)?;
            let feather = match mask.shape {
                Shape::Radial { feather, .. } => {
                    let name = workspace_texts::text_for(code, WorkspaceText::MaskFeather);
                    Some((format!("{name} {feather}"), feather))
                }
                _ => None,
            };
            let tones = MASK_PARAMS
                .into_iter()
                .enumerate()
                .map(|(at, param)| {
                    let value = mask_tone_value(mask.tone, at);
                    let text = feature_texts::text_for(code, FeatureText::EditPanelRow { param, value });
                    (text, value)
                })
                .collect();
            let whole = matches!(mask.shape, Shape::All);
            let picture = match &mask.shape {
                Shape::Picture(picture) => Some(PictureRows {
                    stale: frame.is_some_and(|frame| frame != picture.frame),
                }),
                _ => None,
            };
            Some(Selected {
                index: tool.selected,
                invert: (!whole).then_some(mask.invert),
                limit: (!whole).then(|| Limit {
                    none: mask.range.is_none(),
                    luminance: is_luminance(mask.range.as_ref()),
                    color: is_color(mask.range.as_ref()),
                }),
                range: mask.range.as_ref().map(|range| range_rows(code, range, tool)),
                feather,
                brush: brush.map(|brush| brush_values(code, brush)),
                tones,
                picture,
            })
        });
        (rows, selected)
    });
    Snapshot {
        target: Some(target),
        rows,
        selected,
        spotting,
        overlay: tool.map(|tool| tool.overlay),
        // In the Remove tool its own panel says how the job stands.
        ai: vm
            .ai_view()
            .map(|view| if vm.is_removing() { AiPanelView::default() } else { view }),
    }
}

fn is_luminance(range: Option<&Range>) -> bool {
    range.is_some_and(|range| matches!(range.kind, RangeKind::Luma { .. }))
}

fn is_color(range: Option<&Range>) -> bool {
    range.is_some_and(|range| matches!(range.kind, RangeKind::Color { .. }))
}

/// The values of a luminance range in the order of [`RangeValue::ALL`].
fn luminance_values(kind: &RangeKind) -> Option<[i32; 4]> {
    match *kind {
        RangeKind::Luma {
            from,
            to,
            soft_from,
            soft_to,
        } => Some([from, to, soft_from, soft_to]),
        RangeKind::Color { .. } => None,
    }
}

fn range_rows(code: &str, range: &Range, tool: MaskTool) -> RangeRows {
    let luminance = luminance_values(&range.kind).map(|[from, to, soft_from, soft_to]| {
        [
            (RangeText::From, from),
            (RangeText::To, to),
            (RangeText::SoftLow, soft_from),
            (RangeText::SoftHigh, soft_to),
        ]
        .map(|(text, value)| (format!("{} {value}", range_texts::text_for(code, text)), value))
    });
    let color = match &range.kind {
        RangeKind::Color { tolerance, colors } => {
            let name = range_texts::text_for(code, RangeText::Tolerance);
            Some(ColorRows {
                swatches: colors.iter().take(MAX_RANGE_COLORS).copied().collect(),
                tolerance: (format!("{name} {tolerance}"), *tolerance),
                picking: tool.picking,
                adding: tool.adding,
            })
        }
        RangeKind::Luma { .. } => None,
    };
    RangeRows {
        invert: range.invert,
        luminance,
        color,
    }
}

fn brush_values(code: &str, brush: BrushSettings) -> Brush {
    let named = |text, value: i32| {
        let name = workspace_texts::text_for(code, text);
        (format!("{name} {value}"), value)
    };
    // The size in percent of the long side of the photo.
    let size = f64::from(brush.radius) / 1000.0;
    let name = workspace_texts::text_for(code, WorkspaceText::BrushSize);
    Brush {
        erase: brush.erase,
        size: (format!("{name}: {size:.1} %"), brush.radius),
        softness: named(WorkspaceText::BrushSoftness, brush.softness),
        flow: named(WorkspaceText::BrushFlow, brush.flow),
    }
}

pub(super) fn button(out: &mut PanelBuilder<'_>, id: u32, area: RectD, text: String, active: bool) {
    out.push(id, area, ItemKind::Button { text, active }, true);
}

pub(super) fn slider(out: &mut PanelBuilder<'_>, ids: (u32, u32), text: &str, value: i32, (min, max): (i32, i32)) {
    let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
    out.push(
        ids.0,
        RectD {
            height: LABEL_HEIGHT,
            ..area
        },
        ItemKind::Label { text: text.to_owned() },
        true,
    );
    out.push(
        ids.1,
        RectD {
            y: area.y + LABEL_HEIGHT,
            height: SLIDER_HEIGHT,
            ..area
        },
        ItemKind::Slider {
            value: f64::from(value),
            min: f64::from(min),
            max: f64::from(max),
        },
        true,
    );
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelMasks));
    let Some(target) = &snapshot.target else {
        return;
    };
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width, ..area };
    let right = RectD {
        x: area.right() - width,
        width,
        ..area
    };
    let text = out.text(WorkspaceText::AddLinear);
    button(out, target.index(ADD_LINEAR_CODE), left, text, false);
    let text = out.text(WorkspaceText::AddRadial);
    button(out, target.index(ADD_RADIAL_CODE), right, text, false);
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::AddBrush);
    button(out, target.index(ADD_BRUSH_CODE), area, text, false);
    let area = out.row(ROW);
    let half = ((area.width - GAP) / 2.0).max(0.0);
    let text = range_texts::text_for(out.language(), RangeText::AddLuminance);
    let luminance = RectD { width: half, ..area };
    button(out, target.index(ADD_LUMA_CODE), luminance, text, false);
    let text = range_texts::text_for(out.language(), RangeText::AddColor);
    let color = RectD {
        x: area.right() - half,
        width: half,
        ..area
    };
    button(out, target.index(ADD_COLOR_CODE), color, text, false);
    if let Some(ai) = &snapshot.ai {
        build_ai(ai, target, out);
    }
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::SpotTool);
    button(out, target.index(SPOT_CODE), area, text, snapshot.spotting.is_some());
    let tip = out.text(WorkspaceText::SpotToolTip);
    out.tooltip(target.index(SPOT_CODE), tip);
    for (at, row) in (0..).zip(&snapshot.rows) {
        let area = out.row(ROW);
        let part = ((area.width - 2.0 * GAP) / 4.0).max(0.0);
        let name = RectD {
            width: 2.0 * part,
            ..area
        };
        button(
            out,
            target.index(SELECT_CODE + at),
            name,
            row.name.clone(),
            row.selected,
        );
        let text = out.text(WorkspaceText::MaskOn);
        out.push(
            target.index(ON_CODE + at),
            RectD {
                x: name.right() + GAP,
                width: part,
                ..area
            },
            ItemKind::Check { text, checked: row.on },
            true,
        );
        let text = out.text(WorkspaceText::MaskDelete);
        let delete = RectD {
            x: area.right() - part,
            width: part,
            ..area
        };
        button(out, target.index(DELETE_CODE + at), delete, text, false);
    }
    if let Some(selected) = &snapshot.selected {
        if let Some(checked) = selected.invert {
            let area = out.row(ROW);
            let text = out.text(WorkspaceText::MaskInvert);
            out.push(target.index(INVERT_CODE), area, ItemKind::Check { text, checked }, true);
        }
        if let Some((text, value)) = &selected.feather {
            let ids = (target.index(FEATHER_LABEL_CODE), target.index(FEATHER_CODE));
            slider(out, ids, text, *value, (0, LOCAL_FEATHER_MAX));
        }
        if let Some(brush) = &selected.brush {
            build_brush(brush, target, out);
        }
        build_range(selected, target, out);
        if let Some(picture) = selected.picture {
            build_picture(picture, target, out);
        }
        for ((at, (text, value)), param) in (0..).zip(&selected.tones).zip(MASK_PARAMS) {
            let ids = (target.index(TONE_LABEL_CODE + at), target.index(TONE_CODE + at));
            slider(out, ids, text, *value, mask_param_range(param));
        }
    }
    if let Some(spotting) = &snapshot.spotting {
        build_spots(spotting, target, out);
    }
    if let Some(checked) = snapshot.overlay {
        let area = out.row(ROW);
        let text = out.text(if snapshot.spotting.is_some() {
            WorkspaceText::SpotShowRings
        } else {
            WorkspaceText::MaskShowOverlay
        });
        out.push(
            target.index(OVERLAY_CODE),
            area,
            ItemKind::Check { text, checked },
            true,
        );
        let area = out.row(ROW);
        let text = out.text(WorkspaceText::MaskDone);
        button(out, target.index(DONE_CODE), area, text, false);
    }
}

/// Three rows for a text that may be longer than the panel is wide; no row for those not needed.
pub(super) fn wrapped(out: &mut PanelBuilder<'_>, target: &Target, first: u32, text: &str) {
    out.wrapped_label([first, first + 1, first + 2].map(|code| target.index(code)), text);
}

/// A full-width button.
pub(super) fn wide_button(out: &mut PanelBuilder<'_>, id: u32, text: AiText) {
    let area = out.row(ROW);
    let text = ai_texts::text_for(out.language(), text);
    button(out, id, area, text, false);
}

/// The two buttons of the models, the question about a missing one, the progress and the note.
fn build_ai(ai: &AiPanelView, target: &Target, out: &mut PanelBuilder<'_>) {
    let area = out.row(ROW);
    let half = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width: half, ..area };
    let right = RectD {
        x: area.right() - half,
        width: half,
        ..area
    };
    let buttons = [
        (SUBJECT_CODE, left, AiText::SelectSubject, AiText::SubjectWait),
        (SKY_CODE, right, AiText::SelectSky, AiText::SkyWait),
    ];
    for (code, area, label, wait) in buttons {
        let text = ai_texts::text_for(out.language(), label);
        button(out, target.index(code), area, text, false);
        let tip = ai_texts::text_for(out.language(), wait);
        out.tooltip(target.index(code), tip);
    }
    build_ai_status(ai, target, out);
}

/// The question about a missing model, the progress of a job and what it said.
pub(super) fn build_ai_status(ai: &AiPanelView, target: &Target, out: &mut PanelBuilder<'_>) {
    if let Some(offer) = &ai.offer {
        for (first, line) in (OFFER_CODE..).step_by(3).zip(&offer.lines) {
            wrapped(out, target, first, line);
        }
        if offer.download {
            wide_button(out, target.index(DOWNLOAD_CODE), AiText::Download);
        }
        wide_button(out, target.index(INSTALL_CODE), AiText::InstallFromFile);
        wide_button(out, target.index(AI_CANCEL_CODE), AiText::Cancel);
    }
    if let Some(progress) = &ai.progress {
        wrapped(out, target, PROGRESS_CODE, progress);
        wide_button(out, target.index(AI_CANCEL_CODE), AiText::Cancel);
    }
    if let Some(note) = &ai.note {
        wrapped(out, target, NOTE_CODE, note);
    }
}

/// The values a picture mask has besides those of every mask.
fn build_picture(picture: PictureRows, target: &Target, out: &mut PanelBuilder<'_>) {
    if picture.stale {
        let text = ai_texts::text_for(out.language(), AiText::Stale);
        wrapped(out, target, STALE_CODE, &text);
    }
    wide_button(out, target.index(REMAKE_CODE), AiText::MakeAgain);
    let text = ai_texts::text_for(out.language(), AiText::CorrectHint);
    wrapped(out, target, CORRECT_CODE, &text);
}

fn build_brush(brush: &Brush, target: &Target, out: &mut PanelBuilder<'_>) {
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::BrushErase);
    out.push(
        target.index(BRUSH_ERASE_CODE),
        area,
        ItemKind::Check {
            text,
            checked: brush.erase,
        },
        true,
    );
    let sliders = [
        (BRUSH_SIZE_LABEL_CODE, BRUSH_SIZE_CODE, &brush.size),
        (BRUSH_SOFTNESS_LABEL_CODE, BRUSH_SOFTNESS_CODE, &brush.softness),
        (BRUSH_FLOW_LABEL_CODE, BRUSH_FLOW_CODE, &brush.flow),
    ];
    for (label, code, (text, value)) in sliders {
        if let Some((_, range, _)) = brush_slider_of(code) {
            let ids = (target.index(label), target.index(code));
            slider(out, ids, text, *value, range);
        }
    }
}

/// The limit buttons of the selected mask and the values of its range.
fn build_range(selected: &Selected, target: &Target, out: &mut PanelBuilder<'_>) {
    let text = |out: &PanelBuilder<'_>, text| range_texts::text_for(out.language(), text);
    if let Some(limit) = selected.limit {
        let label = text(out, RangeText::LimitBy);
        out.label(target.index(LIMIT_LABEL_CODE), label);
        let area = out.row(ROW);
        let width = ((area.width - 2.0 * GAP) / 3.0).max(0.0);
        let left = RectD { width, ..area };
        let middle = RectD {
            x: left.right() + GAP,
            width,
            ..area
        };
        let right = RectD {
            x: area.right() - width,
            width,
            ..area
        };
        let none = text(out, RangeText::LimitNone);
        button(out, target.index(LIMIT_NONE_CODE), left, none, limit.none);
        let luminance = text(out, RangeText::LimitLuminance);
        button(out, target.index(LIMIT_LUMA_CODE), middle, luminance, limit.luminance);
        let color = text(out, RangeText::LimitColor);
        button(out, target.index(LIMIT_COLOR_CODE), right, color, limit.color);
    }
    let Some(range) = &selected.range else {
        return;
    };
    for (at, (label, value)) in (0..).zip(range.luminance.iter().flatten()) {
        let ids = (target.index(RANGE_LABEL_CODE + at), target.index(RANGE_CODE + at));
        slider(out, ids, label, *value, (0, RANGE_VALUE_MAX));
    }
    if let Some(color) = &range.color {
        build_color(color, target, out);
    }
    let area = out.row(ROW);
    let invert = text(out, RangeText::Invert);
    out.push(
        target.index(RANGE_INVERT_CODE),
        area,
        ItemKind::Check {
            text: invert,
            checked: range.invert,
        },
        true,
    );
}

/// The switches, the swatches and the tolerance of a colour range.
fn build_color(color: &ColorRows, target: &Target, out: &mut PanelBuilder<'_>) {
    let checks = [
        (COLOR_PICK_CODE, RangeText::PickColor, color.picking),
        (COLOR_ADD_CODE, RangeText::AddToSelection, color.adding),
    ];
    for (code, label, checked) in checks {
        let area = out.row(ROW);
        let text = range_texts::text_for(out.language(), label);
        out.push(target.index(code), area, ItemKind::Check { text, checked }, true);
    }
    if color.swatches.is_empty() {
        let text = if color.picking {
            RangeText::PickHint
        } else {
            RangeText::PickOffHint
        };
        let hint = range_texts::text_for(out.language(), text);
        let [second, third] = COLOR_HINT_MORE;
        out.wrapped_label([COLOR_HINT_CODE, second, third].map(|code| target.index(code)), &hint);
    } else {
        let area = out.row(ROW);
        let tip = range_texts::text_for(out.language(), RangeText::RemoveColor);
        let mut x = area.x;
        for (code, &[red, green, blue]) in (SWATCH_CODE..SWATCH_END).zip(&color.swatches) {
            let rect = RectD { x, width: ROW, ..area };
            let rgb = (u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue);
            out.push(target.index(code), rect, ItemKind::Swatch { rgb, active: false }, true);
            out.tooltip(target.index(code), tip.clone());
            x += ROW + GAP;
        }
    }
    let ids = (target.index(TOLERANCE_LABEL_CODE), target.index(TOLERANCE_CODE));
    slider(out, ids, &color.tolerance.0, color.tolerance.1, (0, RANGE_VALUE_MAX));
}

/// As [`slider_of`], for the sliders of the brush.
fn brush_slider_of(code: u32) -> Option<(BrushValue, (i32, i32), i32)> {
    let neutral = BrushSettings::default();
    match code {
        BRUSH_SIZE_CODE => Some((BrushValue::Size, (BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX), neutral.radius)),
        BRUSH_SOFTNESS_CODE => Some((BrushValue::Softness, (0, 100), neutral.softness)),
        BRUSH_FLOW_CODE => Some((BrushValue::Flow, (1, 100), neutral.flow)),
        _ => None,
    }
}

fn build_spots(spotting: &Spotting, target: &Target, out: &mut PanelBuilder<'_>) {
    out.label(target.index(SPOT_COUNT_CODE), spotting.count.clone());
    let Some(spot) = &spotting.selected else {
        return;
    };
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width, ..area };
    let right = RectD {
        x: area.right() - width,
        width,
        ..area
    };
    let text = out.text(WorkspaceText::SpotHeal);
    let heals = spot.mode == SpotMode::Heal;
    button(out, target.index(SPOT_HEAL_CODE), left, text, heals);
    let text = out.text(WorkspaceText::SpotClone);
    button(out, target.index(SPOT_CLONE_CODE), right, text, !heals);
    let ids = (target.index(SPOT_FEATHER_LABEL_CODE), target.index(SPOT_FEATHER_CODE));
    slider(out, ids, &spot.feather.0, spot.feather.1, (0, LOCAL_FEATHER_MAX));
    let ids = (target.index(SPOT_OPACITY_LABEL_CODE), target.index(SPOT_OPACITY_CODE));
    slider(out, ids, &spot.opacity.0, spot.opacity.1, (1, OPACITY_MAX));
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::MaskDelete);
    button(out, target.index(SPOT_DELETE_CODE), area, text, false);
}

/// As [`slider_of`], for the sliders of a spot.
fn spot_slider_of(code: u32) -> Option<(SpotValue, (i32, i32), i32)> {
    match code {
        SPOT_FEATHER_CODE => Some((SpotValue::Feather, (0, LOCAL_FEATHER_MAX), FEATHER_DEFAULT)),
        SPOT_OPACITY_CODE => Some((SpotValue::Opacity, (1, OPACITY_MAX), OPACITY_MAX)),
        _ => None,
    }
}

/// The value a slider code belongs to, with its range and the value a double click gives.
fn slider_of(code: u32) -> Option<(MaskValue, (i32, i32), i32)> {
    if code == FEATHER_CODE {
        let neutral = crate::viewmodels::main::DEFAULT_FEATHER;
        return Some((MaskValue::Feather, (0, LOCAL_FEATHER_MAX), neutral));
    }
    if code == TOLERANCE_CODE {
        let RangeKind::Color { tolerance, .. } = RangeKind::default_color() else {
            return None;
        };
        return Some((MaskValue::Tolerance, (0, RANGE_VALUE_MAX), tolerance));
    }
    let range = code.checked_sub(RANGE_CODE).and_then(|at| usize::try_from(at).ok());
    if let Some((at, which)) = range.and_then(|at| Some((at, *RangeValue::ALL.get(at)?))) {
        let neutral = luminance_values(&RangeKind::default_luma())?;
        return Some((MaskValue::Range(which), (0, RANGE_VALUE_MAX), *neutral.get(at)?));
    }
    let at = usize::try_from(code.checked_sub(TONE_CODE)?).ok()?;
    let param = MASK_PARAMS.get(at)?;
    Some((MaskValue::Tone(at), mask_param_range(*param), 0))
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let command = if let Some((value, range, neutral)) = slider_of(code) {
        let index = snapshot.selected.as_ref()?.index;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. } => Command::Set(index, value, at(position)?),
            Outcome::Drag { at: position, .. } => Command::Drag(index, value, at(position)?),
            // Without the item the drag still ends.
            Outcome::DragEnd { at: position, .. } => Command::DragEnd(at(position).map(|to| (index, value, to))),
            Outcome::DragCancel(_) => Command::DragEnd(None),
            Outcome::DoubleClick(_) => Command::Set(index, value, neutral),
            _ => return None,
        }
    } else if let Some((value, range, neutral)) = spot_slider_of(code) {
        let index = snapshot.spotting.as_ref()?.selected.as_ref()?.index;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. } => Command::SpotSet(index, value, at(position)?),
            Outcome::Drag { at: position, .. } => Command::SpotDrag(index, value, at(position)?),
            Outcome::DragEnd { at: position, .. } => Command::SpotDragEnd(at(position).map(|to| (index, value, to))),
            Outcome::DragCancel(_) => Command::SpotDragEnd(None),
            Outcome::DoubleClick(_) => Command::SpotSet(index, value, neutral),
            _ => return None,
        }
    } else if let Some((value, range, neutral)) = brush_slider_of(code) {
        // Refused when the list on screen has no brush.
        snapshot.selected.as_ref()?.brush.as_ref()?;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. }
            | Outcome::Drag { at: position, .. }
            | Outcome::DragEnd { at: position, .. } => Command::BrushSet(value, at(position)?),
            Outcome::DoubleClick(_) => Command::BrushSet(value, neutral),
            _ => return None,
        }
    } else {
        if !matches!(outcome, Outcome::Click { .. }) {
            return None;
        }
        let row = |base: u32| -> Option<usize> {
            let at = usize::try_from(code.checked_sub(base)?).ok()?;
            (at < snapshot.rows.len()).then_some(at)
        };
        let spot = || -> Option<usize> { Some(snapshot.spotting.as_ref()?.selected.as_ref()?.index) };
        match code {
            SUBJECT_CODE => Command::SelectAi(PictureOrigin::Subject),
            SKY_CODE => Command::SelectAi(PictureOrigin::Sky),
            DOWNLOAD_CODE => Command::AiDownload,
            INSTALL_CODE => Command::AiInstall,
            AI_CANCEL_CODE => Command::AiCancel,
            REMAKE_CODE => Command::Remake(snapshot.selected.as_ref()?.index),
            SPOT_CODE => Command::Spot,
            SPOT_HEAL_CODE => Command::SpotMode(spot()?, SpotMode::Heal),
            SPOT_CLONE_CODE => Command::SpotMode(spot()?, SpotMode::Clone),
            SPOT_DELETE_CODE => Command::SpotDelete(spot()?),
            ADD_LINEAR_CODE => Command::Add(MaskKind::Linear),
            ADD_RADIAL_CODE => Command::Add(MaskKind::Radial),
            ADD_BRUSH_CODE => Command::Add(MaskKind::Brush),
            ADD_LUMA_CODE => Command::Add(MaskKind::Luminance),
            ADD_COLOR_CODE => Command::Add(MaskKind::Color),
            LIMIT_NONE_CODE => Command::Limit(snapshot.selected.as_ref()?.index, RangeChoice::None),
            LIMIT_LUMA_CODE => Command::Limit(snapshot.selected.as_ref()?.index, RangeChoice::Luminance),
            LIMIT_COLOR_CODE => Command::Limit(snapshot.selected.as_ref()?.index, RangeChoice::Color),
            COLOR_PICK_CODE => Command::ColorPick,
            COLOR_ADD_CODE => Command::ColorAdd,
            SWATCH_CODE..SWATCH_END => {
                let at = usize::try_from(code - SWATCH_CODE).ok()?;
                Command::ColorRemove(snapshot.selected.as_ref()?.index, at)
            }
            RANGE_INVERT_CODE => Command::RangeInvert(snapshot.selected.as_ref()?.index),
            BRUSH_ERASE_CODE => Command::BrushErase,
            INVERT_CODE => Command::Invert(snapshot.selected.as_ref()?.index),
            OVERLAY_CODE => Command::Overlay,
            DONE_CODE => Command::Done,
            SELECT_CODE..ON_CODE => Command::Select(row(SELECT_CODE)?),
            ON_CODE..DELETE_CODE => Command::On(row(ON_CODE)?),
            DELETE_CODE..TONE_LABEL_CODE => Command::Delete(row(DELETE_CODE)?),
            _ => return None,
        }
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Target {
        photo,
        folder_epoch,
        gesture,
    } = &action.target;
    // The scene on screen may be older than a photo change, a cancelled drag or another list of masks.
    if vm.edit_gesture() != Some(*gesture) {
        return ChangeSet::default();
    }
    let epoch = *folder_epoch;
    match action.command {
        Command::Add(kind) => vm.add_mask(photo, epoch, kind),
        Command::Select(index) => vm.select_mask(photo, epoch, index),
        Command::On(index) => vm.toggle_mask(photo, epoch, index),
        Command::Delete(index) => vm.delete_mask(photo, epoch, index),
        Command::Invert(index) => vm.invert_mask(photo, epoch, index),
        Command::Limit(index, limit) => vm.limit_mask(photo, epoch, index, limit),
        Command::RangeInvert(index) => vm.invert_mask_range(photo, epoch, index),
        Command::ColorPick => vm.toggle_color_pick(photo, epoch),
        Command::ColorAdd => vm.toggle_color_add(photo, epoch),
        Command::ColorRemove(index, at) => vm.remove_range_color(photo, epoch, index, at),
        Command::Set(index, value, to) => vm.set_mask_value(photo, epoch, index, value, to, false),
        Command::Drag(index, value, to) => vm.set_mask_value(photo, epoch, index, value, to, true),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(index, value, to)| vm.set_mask_value(photo, epoch, index, value, to, true))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::BrushSet(value, to) => vm.set_brush_value(value, to),
        Command::BrushErase => vm.toggle_brush_erase(),
        Command::Overlay => vm.toggle_mask_overlay(),
        Command::Done => vm.close_masks(),
        Command::SelectAi(origin) => vm.select_ai_mask(photo, epoch, origin),
        Command::AiDownload => vm.ai_download(),
        Command::AiInstall => vm.ai_install_from_file(),
        Command::AiCancel => vm.cancel_ai(),
        Command::Remake(index) => vm.remake_ai_mask(photo, epoch, index),
        Command::Spot => vm.toggle_spot_tool(photo, epoch),
        Command::SpotMode(index, mode) => vm.set_spot_mode(photo, epoch, index, mode),
        Command::SpotDelete(index) => vm.delete_spot(photo, epoch, index),
        Command::SpotSet(index, value, to) => vm.set_spot_value(photo, epoch, index, value, to, false),
        Command::SpotDrag(index, value, to) => vm.set_spot_value(photo, epoch, index, value, to, true),
        Command::SpotDragEnd(last) => {
            let mut changes = last
                .map(|(index, value, to)| vm.set_spot_value(photo, epoch, index, value, to, true))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
    }
}
