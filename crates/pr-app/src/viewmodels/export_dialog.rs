//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): everything the export options dialog decides. The Win32
//! dialog only copies between its controls and [`ExportDialogModel`]. Pure.

use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::Arc;

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::is_name_pattern;
use pr_core::edit::export_settings::{
    ExportDialogRequest, ExportDialogResult, ExportOptions, ExportPreset, ExportPresetChange, ExportTarget,
    MAX_PRESETS, MAX_WATERMARK_TEXT, Sharpening, Upscale, Watermark, WatermarkAnchor, WatermarkSource,
};
use pr_core::edit::preset::preset_name;
use pr_core::text::ignore_case_key;

/// The longest sides offered between "Original" and "Other", in the order of the list.
pub const SIDE_CHOICES: [i32; 4] = [4096, 2560, 2048, 1600];
/// The entry of the list that keeps the size.
pub const SIDE_ORIGINAL: usize = 0;
/// The entry of the list that takes a typed side.
pub const SIDE_OTHER: usize = SIDE_CHOICES.len() + 1;

const QUALITY_RANGE: RangeInclusive<i32> = 1..=100;
const SIDE_RANGE: RangeInclusive<i32> = 16..=65_535;
const OPACITY_RANGE: RangeInclusive<i32> = 1..=100;
const MARGIN_RANGE: RangeInclusive<i32> = 0..=20;

/// What the watermark draws.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MarkKind {
    #[default]
    None,
    Text,
    Picture,
}

impl MarkKind {
    /// In the order of the list.
    pub const ALL: [Self; 3] = [Self::None, Self::Text, Self::Picture];

    /// The size a new watermark of this kind has, and the sizes it takes.
    #[must_use]
    pub const fn size_range(self) -> RangeInclusive<i32> {
        match self {
            Self::Picture => 1..=100,
            Self::None | Self::Text => 1..=20,
        }
    }
}

/// The values of the controls, as typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportForm {
    pub format: ExportFormat,
    pub quality: String,
    /// The index in the list of sides: [`SIDE_ORIGINAL`], then [`SIDE_CHOICES`], then [`SIDE_OTHER`].
    pub side: usize,
    pub side_other: String,
    pub upscale: Option<Upscale>,
    pub mark: MarkKind,
    pub text: String,
    pub white: bool,
    pub shadow: bool,
    pub picture: String,
    pub anchor: WatermarkAnchor,
    /// Text and picture keep a size each.
    pub text_size: String,
    pub picture_size: String,
    pub opacity: String,
    pub margin: String,
    /// The box of the preset name.
    pub name: String,
    /// Empty: the name of the photo.
    pub name_pattern: String,
    /// Empty: `Export` beside each photo.
    pub folder: String,
    pub sharpening: Sharpening,
    /// The file keeps rating, label and keywords.
    pub keywords_rating: bool,
    /// The file keeps the position of the photo.
    pub keep_location: bool,
}

impl ExportForm {
    /// The size of the kind now chosen.
    #[must_use]
    pub fn size(&self) -> &str {
        match self.mark {
            MarkKind::Picture => &self.picture_size,
            MarkKind::None | MarkKind::Text => &self.text_size,
        }
    }

    pub fn set_size(&mut self, size: String) {
        match self.mark {
            MarkKind::Picture => self.picture_size = size,
            MarkKind::None | MarkKind::Text => self.text_size = size,
        }
    }

    fn blank() -> Self {
        Self {
            format: ExportFormat::Jpeg,
            quality: String::new(),
            side: SIDE_ORIGINAL,
            side_other: String::new(),
            upscale: None,
            mark: MarkKind::None,
            text: String::new(),
            white: true,
            shadow: true,
            picture: String::new(),
            anchor: WatermarkAnchor::default(),
            text_size: Watermark::TEXT_SIZE.to_string(),
            picture_size: Watermark::IMAGE_SIZE.to_string(),
            opacity: Watermark::OPACITY.to_string(),
            margin: Watermark::MARGIN.to_string(),
            name: String::new(),
            name_pattern: String::new(),
            folder: String::new(),
            sharpening: Sharpening::None,
            keywords_rating: false,
            keep_location: false,
        }
    }

    /// Shows `options`. Without a watermark the values of the watermark controls stay.
    fn show(&mut self, options: &ExportOptions) {
        self.format = options.format;
        self.quality = options.quality.to_string();
        self.upscale = options.upscale;
        self.side = match options.longest_side {
            None => SIDE_ORIGINAL,
            Some(side) => SIDE_CHOICES
                .iter()
                .position(|choice| *choice == side)
                .map_or(SIDE_OTHER, |at| at + 1),
        };
        self.side_other = match options.longest_side {
            Some(side) if self.side == SIDE_OTHER => side.to_string(),
            _ => String::new(),
        };
        self.name_pattern = options.target.name_pattern.clone().unwrap_or_default();
        self.folder = options.target.folder.clone().unwrap_or_default();
        self.sharpening = options.sharpening;
        self.keywords_rating = options.keywords_rating;
        self.keep_location = options.keep_location;
        match &options.watermark {
            Some(mark) => self.show_mark(mark),
            None => self.mark = MarkKind::None,
        }
    }

    fn show_mark(&mut self, mark: &Watermark) {
        match &mark.source {
            WatermarkSource::Text { text, white, shadow } => {
                self.mark = MarkKind::Text;
                self.text.clone_from(text);
                self.white = *white;
                self.shadow = *shadow;
            }
            WatermarkSource::Image { path } => {
                self.mark = MarkKind::Picture;
                self.picture.clone_from(path);
            }
        }
        self.set_size(mark.size.to_string());
        self.anchor = mark.anchor;
        self.opacity = mark.opacity.to_string();
        self.margin = mark.margin.to_string();
    }
}

/// What keeps the options from being used, the first in the order of the controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDialogError {
    Quality,
    Side,
    TextEmpty,
    TextTooLong,
    TextUnusable,
    Picture,
    /// The size of this kind of watermark.
    Size(MarkKind),
    Opacity,
    Margin,
    NamePattern,
    Folder,
}

/// A control that can be disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportControl {
    Quality,
    /// The list of longest sides.
    Side,
    SideOther,
    /// The list of enlargements.
    Upscale,
    /// The list of watermark kinds.
    Mark,
    Text,
    Colour,
    Shadow,
    Picture,
    Browse,
    Anchor,
    Size,
    Opacity,
    Margin,
    /// The list of output sharpenings.
    Sharpening,
    SavePreset,
    DeletePreset,
    Export,
    SaveSettings,
}

impl ExportControl {
    pub const ALL: [Self; 19] = [
        Self::Quality,
        Self::Side,
        Self::SideOther,
        Self::Upscale,
        Self::Mark,
        Self::Text,
        Self::Colour,
        Self::Shadow,
        Self::Picture,
        Self::Browse,
        Self::Anchor,
        Self::Size,
        Self::Opacity,
        Self::Margin,
        Self::Sharpening,
        Self::SavePreset,
        Self::DeletePreset,
        Self::Export,
        Self::SaveSettings,
    ];
}

/// What [`ExportDialogModel::save_preset`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetStep {
    Saved,
    /// Already saved under this spelling with these options.
    Unchanged,
    /// The preset of this name would be replaced: ask, then save again with `replace`.
    AskReplace(String),
    /// [`MAX_PRESETS`] are saved.
    Full,
    /// The name or the options cannot be saved.
    Refused,
}

/// The three ways out of the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportDialogButton {
    Export,
    SaveSettings,
    /// Also Esc and the close button.
    Cancel,
}

fn number(text: &str, range: RangeInclusive<i32>) -> Option<i32> {
    text.trim().parse().ok().filter(|value| range.contains(value))
}

/// The state of the export options dialog.
#[derive(Debug, Clone)]
pub struct ExportDialogModel {
    pub form: ExportForm,
    original: ExportOptions,
    upscale_offered: bool,
    presets: Vec<ExportPreset>,
    changes: Vec<ExportPresetChange>,
}

impl ExportDialogModel {
    #[must_use]
    pub fn new(request: &ExportDialogRequest) -> Self {
        let mut form = ExportForm::blank();
        // A watermark that is off keeps its values in the controls, for when it is chosen again.
        if let Some(mark) = &request.mark {
            form.show_mark(mark);
        }
        form.show(&request.options);
        Self {
            form,
            original: request.options.clone(),
            upscale_offered: request.upscale_offered,
            presets: request.presets.clone(),
            changes: Vec::new(),
        }
    }

    /// A longest side was chosen in its list: it clears the enlargement.
    pub fn side_chosen(&mut self) {
        if self.form.side != SIDE_ORIGINAL {
            self.form.upscale = None;
        }
    }

    /// An enlargement was chosen in its list: it clears the longest side.
    pub fn upscale_chosen(&mut self) {
        if self.form.upscale.is_some() {
            self.form.side = SIDE_ORIGINAL;
            self.form.side_other.clear();
        }
    }

    /// The presets with what was saved and deleted here.
    #[must_use]
    pub fn presets(&self) -> &[ExportPreset] {
        &self.presets
    }

    /// The preset the name box names, ignoring case.
    #[must_use]
    pub fn named_preset(&self) -> Option<usize> {
        let key = ignore_case_key(&preset_name(&self.form.name)?);
        self.presets
            .iter()
            .position(|preset| ignore_case_key(&preset.name) == key)
    }

    /// Shows the preset at `index`; `false` when there is none.
    pub fn choose_preset(&mut self, index: usize) -> bool {
        let Some(preset) = self.presets.get(index) else {
            return false;
        };
        self.form.show(&preset.options);
        self.form.name.clone_from(&preset.name);
        true
    }

    /// Controls without effect are not checked.
    #[must_use]
    pub fn error(&self) -> Option<ExportDialogError> {
        self.file_error().or_else(|| self.target_error())
    }

    fn target_error(&self) -> Option<ExportDialogError> {
        let pattern = self.form.name_pattern.trim();
        if !pattern.is_empty() && !is_name_pattern(pattern) {
            return Some(ExportDialogError::NamePattern);
        }
        let folder = self.form.folder.trim();
        if !folder.is_empty() && (folder.chars().any(char::is_control) || !Path::new(folder).is_absolute()) {
            return Some(ExportDialogError::Folder);
        }
        None
    }

    fn file_error(&self) -> Option<ExportDialogError> {
        let form = &self.form;
        if form.format.uses_quality() && number(&form.quality, QUALITY_RANGE).is_none() {
            return Some(ExportDialogError::Quality);
        }
        if form.format.takes_size() && form.side == SIDE_OTHER && number(&form.side_other, SIDE_RANGE).is_none() {
            return Some(ExportDialogError::Side);
        }
        if !form.format.takes_mark() {
            return None;
        }
        match form.mark {
            MarkKind::None => return None,
            MarkKind::Text => {
                let text = form.text.trim();
                if text.is_empty() {
                    return Some(ExportDialogError::TextEmpty);
                }
                if text.chars().count() > MAX_WATERMARK_TEXT {
                    return Some(ExportDialogError::TextTooLong);
                }
                if text.chars().any(char::is_control) {
                    return Some(ExportDialogError::TextUnusable);
                }
            }
            MarkKind::Picture => {
                if form.picture.is_empty() || form.picture.chars().any(char::is_control) {
                    return Some(ExportDialogError::Picture);
                }
            }
        }
        if number(form.size(), form.mark.size_range()).is_none() {
            return Some(ExportDialogError::Size(form.mark));
        }
        if number(&form.opacity, OPACITY_RANGE).is_none() {
            return Some(ExportDialogError::Opacity);
        }
        if number(&form.margin, MARGIN_RANGE).is_none() {
            return Some(ExportDialogError::Margin);
        }
        None
    }

    /// The options on screen; `None` while there is an [`Self::error`].
    #[must_use]
    pub fn options(&self) -> Option<ExportOptions> {
        if self.error().is_some() {
            return None;
        }
        let form = &self.form;
        let longest_side = match form.side {
            SIDE_OTHER => number(&form.side_other, SIDE_RANGE)
                // Of a format without a size the box is disabled and may hold anything.
                .or_else(|| self.original.longest_side.filter(|_| !form.format.takes_size())),
            side => side.checked_sub(1).and_then(|at| SIDE_CHOICES.get(at).copied()),
        };
        let source = match form.mark {
            MarkKind::None => None,
            MarkKind::Text => Some(WatermarkSource::Text {
                text: form.text.clone(),
                white: form.white,
                shadow: form.shadow,
            }),
            MarkKind::Picture => Some(WatermarkSource::Image {
                path: form.picture.clone(),
            }),
        };
        let watermark = source.and_then(|source| {
            let mark = Watermark {
                source,
                anchor: form.anchor,
                size: number(form.size(), form.mark.size_range())?,
                opacity: number(&form.opacity, OPACITY_RANGE)?,
                margin: number(&form.margin, MARGIN_RANGE)?,
            };
            mark.clamped().map(Arc::new)
        });
        // Of a format without a watermark the boxes are disabled: ones that cannot be used keep the stored mark.
        let watermark = match watermark {
            None if !form.format.takes_mark() && form.mark != MarkKind::None => self.original.watermark.clone(),
            watermark => watermark,
        };
        Some(ExportOptions {
            format: form.format,
            // Of another format the box is disabled and may hold anything.
            quality: number(&form.quality, QUALITY_RANGE).unwrap_or_else(|| self.original.quality.clamp(1, 100)),
            longest_side,
            watermark,
            upscale: form.upscale.filter(|_| longest_side.is_none()),
            target: ExportTarget {
                name_pattern: Some(form.name_pattern.clone()),
                folder: Some(form.folder.clone()),
            }
            .cleaned(),
            sharpening: form.sharpening,
            keywords_rating: form.keywords_rating,
            keep_location: form.keep_location,
        })
    }

    #[must_use]
    pub fn enabled(&self, control: ExportControl) -> bool {
        let format = self.form.format;
        // What the watermark boxes show as chosen; none of them acts on a format without a watermark.
        let mark = if format.takes_mark() {
            self.form.mark
        } else {
            MarkKind::None
        };
        match control {
            ExportControl::Quality => format.uses_quality(),
            ExportControl::Side => format.takes_size(),
            ExportControl::SideOther => format.takes_size() && self.form.side == SIDE_OTHER,
            ExportControl::Upscale => self.upscale_offered && Upscale::takes(format),
            ExportControl::Mark => format.takes_mark(),
            ExportControl::Sharpening => format.takes_size(),
            ExportControl::Text | ExportControl::Colour | ExportControl::Shadow => mark == MarkKind::Text,
            ExportControl::Picture | ExportControl::Browse => mark == MarkKind::Picture,
            ExportControl::Anchor | ExportControl::Size | ExportControl::Opacity | ExportControl::Margin => {
                mark != MarkKind::None
            }
            ExportControl::SavePreset => self.error().is_none() && preset_name(&self.form.name).is_some(),
            ExportControl::DeletePreset => self.named_preset().is_some(),
            ExportControl::Export | ExportControl::SaveSettings => self.error().is_none(),
        }
    }

    /// Whether the line about 16 bit shows.
    #[must_use]
    pub fn shows_sixteen_note(&self) -> bool {
        self.form.format.sixteen()
    }

    /// Saves the options on screen under the name in the box; another preset of that name only with `replace`.
    pub fn save_preset(&mut self, replace: bool) -> PresetStep {
        let (Some(name), Some(options)) = (preset_name(&self.form.name), self.options()) else {
            return PresetStep::Refused;
        };
        let found = self.named_preset();
        let replacing = match found.and_then(|at| self.presets.get(at)) {
            Some(old) if old.name == name && old.options == options => return PresetStep::Unchanged,
            Some(old) if !replace => return PresetStep::AskReplace(old.name.clone()),
            Some(old) => Some(old.clone()),
            None if self.presets.len() >= MAX_PRESETS => return PresetStep::Full,
            None => None,
        };
        let preset = ExportPreset {
            name: name.clone(),
            options: options.clone(),
        };
        match found.and_then(|at| self.presets.get_mut(at)) {
            Some(old) => *old = preset,
            None => self.presets.push(preset),
        }
        self.changes.push(ExportPresetChange::Save {
            name,
            options,
            replacing,
        });
        PresetStep::Saved
    }

    /// The stored name of the preset [`Self::delete_preset`] would delete.
    #[must_use]
    pub fn delete_target(&self) -> Option<&str> {
        let preset = self.presets.get(self.named_preset()?)?;
        Some(&preset.name)
    }

    /// Deletes the preset the name box names; `false` when it names none.
    pub fn delete_preset(&mut self) -> bool {
        let Some(at) = self.named_preset() else {
            return false;
        };
        let removed = self.presets.remove(at);
        self.changes.push(ExportPresetChange::Delete { name: removed.name });
        self.form.name.clear();
        true
    }

    /// How the dialog ends with `button`. `None`: the options cannot be used, or Cancel with nothing to keep.
    #[must_use]
    pub fn result(&self, button: ExportDialogButton) -> Option<ExportDialogResult> {
        let (options, run) = match button {
            ExportDialogButton::Export => (self.options()?, true),
            ExportDialogButton::SaveSettings => (self.options()?, false),
            ExportDialogButton::Cancel if self.changes.is_empty() => return None,
            ExportDialogButton::Cancel => (self.original.clone(), false),
        };
        Some(ExportDialogResult {
            options,
            run,
            preset_changes: self.changes.clone(),
        })
    }
}
